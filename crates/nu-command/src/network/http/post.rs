use crate::network::http::client::{
    HttpBody, RequestFlags, RequestMetadata, add_unix_socket_flag, check_response_redirection,
    expand_unix_socket_path, handle_transport_error, http_client, http_client_pool,
    http_parse_redirect_mode, http_parse_url, request_add_authorization_header,
    request_add_custom_headers, request_handle_response, request_set_host_header,
    request_set_timeout, send_request, transport_error_response,
};
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;

#[derive(Clone)]
pub struct HttpPost;

impl Command for HttpPost {
    fn name(&self) -> &str {
        "http post"
    }

    fn signature(&self) -> Signature {
        let sig = Signature::build("http post")
            .input_output_types(vec![(Type::Any, Type::Any)])
            .allow_variants_without_examples(true)
            .required("URL", SyntaxShape::String, "The URL to post to.")
            .optional(
                "data",
                SyntaxShape::Any,
                "The contents of the post body. Required unless part of a pipeline.",
            )
            .named(
                "user",
                SyntaxShape::Any,
                "The username when authenticating.",
                Some('u'),
            )
            .named(
                "password",
                SyntaxShape::Any,
                "The password when authenticating.",
                Some('p'),
            )
            .param(
                Flag::new("content-type")
                    .short('t')
                    .arg(SyntaxShape::Any)
                    .desc("The MIME type of content to post.")
                    .completion(Completion::new_list(&[
                        "application/json",
                        "application/x-www-form-urlencoded",
                        "multipart/form-data",
                    ])),
            )
            .named(
                "max-time",
                SyntaxShape::Duration,
                "Max duration before timeout occurs.",
                Some('m'),
            )
            .named(
                "headers",
                SyntaxShape::Any,
                "Custom headers you want to add.",
                Some('H'),
            )
            .switch(
                "raw",
                "Return values as a string instead of a table.",
                Some('r'),
            )
            .switch(
                "insecure",
                "Allow insecure server connections when using SSL.",
                Some('k'),
            )
            .switch(
                "full",
                "Returns the full response instead of only the body.",
                Some('f'),
            )
            .switch(
                "allow-errors",
                "Do not fail on transport errors (timeout, DNS failure, refused connection) or server error codes; returns nothing (or under --full a record with an error field; status is null when no response arrived).",
                Some('e'),
            )
            .switch("pool", "Using a global pool as a client.", None)
            .param(
                Flag::new("redirect-mode")
                    .short('R')
                    .arg(SyntaxShape::String)
                    .desc(
                        "What to do when encountering redirects. Default: 'follow'. Valid \
                         options: 'follow' ('f'), 'manual' ('m'), 'error' ('e').",
                    )
                    .completion(nu_protocol::Completion::new_list(
                        super::client::RedirectMode::MODES,
                    )),
            )
            .filter()
            .category(Category::Network);

        add_unix_socket_flag(sig)
    }

    fn description(&self) -> &str {
        "Send a POST request to a URL with a request body."
    }

    fn extra_description(&self) -> &str {
        "Performs HTTP POST operation."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["network", "send", "push"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        run_post(engine_state, stack, call, input)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Create a resource by posting a JSON record.",
                example: "http post --content-type application/json https://api.example.com/items {name: widget, price: 9.99}",
                result: None,
            },
            Example {
                description: "Post a text body and read the status code of the response.",
                example: "http post https://www.example.com/echo 'hello' | metadata | get http_response.status",
                result: None,
            },
            Example {
                description: "Post JSON that was produced by another command.",
                example: "'{name: widget}' | from json | to json | http post --content-type application/json https://api.example.com/items",
                result: None,
            },
            Example {
                description: "Upload a binary payload as the request body.",
                example: "'logo data' | into binary | http post --content-type application/octet-stream https://upload.example.com/logo",
                result: None,
            },
            Example {
                description: "Post with authentication and keep the full response.",
                example: "http post --user myuser --password mypass --full https://api.example.com/items {name: widget} | select status body",
                result: None,
            },
            Example {
                description: "Post JSON with a request id header and a short timeout.",
                example: "http post --max-time 10sec --headers {X-Request-Id: 'req-42'} --content-type application/json https://api.example.com/items {name: widget}",
                result: None,
            },
            Example {
                description: "Read a plain-text echo response instead of parsing it.",
                example: "http post --raw https://www.example.com/echo 'hello' | str trim",
                result: None,
            },
            Example {
                description: "Post to a staging host with a self-signed certificate, returning redirects to the caller.",
                example: "http post --insecure --redirect-mode manual --full --content-type application/json https://staging.example.com/items {name: widget} | select status headers",
                result: None,
            },
            Example {
                description: "Keep the response body even when the server rejects the new resource.",
                example: "http post --allow-errors --full --content-type application/json https://api.example.com/items {name: widget} | select status body",
                result: None,
            },
            Example {
                description: "Create a resource through the shared connection pool.",
                example: "http post --pool --content-type application/json https://api.example.com/items {name: widget}",
                result: None,
            },
            Example {
                description: "Ask a daemon over its Unix socket to create a container.",
                example: "http post --unix-socket /var/run/docker.sock --content-type application/json http://localhost/containers/create {Image: nginx}",
                result: None,
            },
        ]
    }
}

struct Arguments {
    url: Value,
    headers: Option<Value>,
    data: HttpBody,
    content_type: Option<String>,
    raw: bool,
    insecure: bool,
    user: Option<String>,
    password: Option<String>,
    timeout: Option<Value>,
    full: bool,
    allow_errors: bool,
    redirect: Option<Spanned<String>>,
    unix_socket: Option<Spanned<String>>,
    pool: bool,
}

pub fn run_post(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let (data, maybe_metadata) = call
        .opt::<Value>(engine_state, stack, 1)?
        .map(|v| (Some(HttpBody::Value(v)), None))
        .unwrap_or_else(|| match input {
            PipelineData::Value(v, metadata) => (Some(HttpBody::Value(v)), metadata),
            PipelineData::ByteStream(byte_stream, metadata) => {
                (Some(HttpBody::ByteStream(byte_stream)), metadata)
            }
            _ => (None, None),
        });
    let content_type = call
        .get_flag(engine_state, stack, "content-type")?
        .or_else(|| maybe_metadata.and_then(|m| m.content_type));

    let Some(data) = data else {
        return Err(ShellError::Generic(GenericError::new(
            "Data must be provided either through pipeline or positional argument",
            "",
            call.head,
        )));
    };

    let args = Arguments {
        url: call.req(engine_state, stack, 0)?,
        headers: call.get_flag(engine_state, stack, "headers")?,
        data,
        content_type,
        raw: call.has_flag(engine_state, stack, "raw")?,
        insecure: call.has_flag(engine_state, stack, "insecure")?,
        user: call.get_flag(engine_state, stack, "user")?,
        password: call.get_flag(engine_state, stack, "password")?,
        timeout: call.get_flag(engine_state, stack, "max-time")?,
        full: call.has_flag(engine_state, stack, "full")?,
        allow_errors: call.has_flag(engine_state, stack, "allow-errors")?,
        redirect: call.get_flag(engine_state, stack, "redirect-mode")?,
        unix_socket: call.get_flag(engine_state, stack, "unix-socket")?,
        pool: call.has_flag(engine_state, stack, "pool")?,
    };

    helper(engine_state, stack, call, args)
}

// Helper function that actually goes to retrieve the resource from the url given
// The Option<String> return a possible file extension which can be used in AutoConvert commands
fn helper(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    args: Arguments,
) -> Result<PipelineData, ShellError> {
    let span = args.url.span();
    let Spanned {
        item: requested_url,
        span: request_span,
    } = http_parse_url(call, span, args.url)?;
    let redirect_mode = http_parse_redirect_mode(args.redirect)?;

    let cwd = engine_state.cwd(None)?;
    let unix_socket_path = expand_unix_socket_path(args.unix_socket, &cwd);

    let mut request = if args.pool {
        http_client_pool(engine_state, stack)?.post(&requested_url)
    } else {
        let client = http_client(
            args.insecure,
            redirect_mode,
            unix_socket_path,
            engine_state,
            stack,
        )?;
        client.post(&requested_url)
    };

    request = request_set_timeout(args.timeout, request)?;
    request = request_add_authorization_header(args.user, args.password, request);
    request = request_add_custom_headers(args.headers, request)?;
    request = request_set_host_header(&requested_url, request);

    let (response, request_headers) = send_request(
        engine_state,
        request,
        request_span,
        args.data,
        args.content_type,
        call.head,
        engine_state.signals(),
    );

    let request_flags = RequestFlags {
        raw: args.raw,
        full: args.full,
        allow_errors: args.allow_errors,
    };

    let response = handle_transport_error(response, args.allow_errors)?;
    let Some(response) = response else {
        return Ok(transport_error_response(args.full, span));
    };

    check_response_redirection(redirect_mode, span, &response)?;
    request_handle_response(
        engine_state,
        stack,
        RequestMetadata {
            requested_url: &requested_url,
            span,
            headers: request_headers,
            redirect_mode,
            flags: request_flags,
        },
        response,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(HttpPost)
    }
}
