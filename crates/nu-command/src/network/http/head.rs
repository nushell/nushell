use crate::network::http::client::{
    RedirectMode, RequestFlags, RequestMetadata, add_unix_socket_flag, check_response_redirection,
    expand_unix_socket_path, extract_response_headers, handle_response_status,
    handle_transport_error, headers_to_nu, http_client, http_client_pool, http_parse_redirect_mode,
    http_parse_url, request_add_authorization_header, request_add_custom_headers,
    request_handle_response, request_set_host_header, request_set_timeout, send_request_no_body,
    transport_error_response,
};
use nu_engine::command_prelude::*;
use nu_protocol::Signals;

#[derive(Clone)]
pub struct HttpHead;

impl Command for HttpHead {
    fn name(&self) -> &str {
        "http head"
    }

    fn signature(&self) -> Signature {
        let sig = Signature::build("http head")
            .input_output_types(vec![(Type::Nothing, Type::Any)])
            .allow_variants_without_examples(true)
            .required(
                "URL",
                SyntaxShape::String,
                "The URL to fetch the contents from.",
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
                "full",
                "Returns the full response instead of only the headers.",
                Some('f'),
            )
            .switch(
                "insecure",
                "Allow insecure server connections when using SSL.",
                Some('k'),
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
                    .completion(Completion::new_list(RedirectMode::MODES)),
            )
            .filter()
            .category(Category::Network);

        add_unix_socket_flag(sig)
    }

    fn description(&self) -> &str {
        "Get the headers from a URL."
    }

    fn extra_description(&self) -> &str {
        "Performs HTTP HEAD operation."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["network", "request", "curl", "wget", "headers", "header"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        run_head(engine_state, stack, call, input)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Check the content type of a file before downloading it.",
                example: "http head https://www.example.com/report.pdf | where name == 'content-type' | get value",
                result: None,
            },
            Example {
                description: "Read the status of a HEAD request, which is otherwise discarded.",
                example: "http head --full https://www.example.com | get status",
                result: None,
            },
            Example {
                description: "Check a protected endpoint with credentials.",
                example: "http head --user myuser --password mypass https://api.example.com/me",
                result: None,
            },
            Example {
                description: "Check that a staging link still resolves when its certificate is not trusted.",
                example: "http head --max-time 5sec --insecure --allow-errors https://staging.example.com",
                result: None,
            },
            Example {
                description: "Check a protected endpoint with a bearer token header.",
                example: "http head --headers {Authorization: 'Bearer 1234567890'} https://api.example.com/me | where name == 'content-type' | get value",
                result: None,
            },
            Example {
                description: "Check where a moved resource points without following the redirect.",
                example: "http head --full --redirect-mode manual https://www.example.com/old-report.pdf | select status headers",
                result: None,
            },
            Example {
                description: "Check that a daemon answers over its Unix socket.",
                example: "http head --full --unix-socket /var/run/docker.sock http://localhost/_ping | get status",
                result: None,
            },
            Example {
                description: "Check an endpoint through the shared connection pool.",
                example: "http head --pool --full https://api.example.com/health | get status",
                result: None,
            },
        ]
    }
}

struct Arguments {
    url: Value,
    headers: Option<Value>,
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

fn run_head(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    _input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let args = Arguments {
        url: call.req(engine_state, stack, 0)?,
        headers: call.get_flag(engine_state, stack, "headers")?,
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

    helper(engine_state, stack, call, args, engine_state.signals())
}

// Helper function that actually goes to retrieve the resource from the url given
fn helper(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    args: Arguments,
    signals: &Signals,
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
        http_client_pool(engine_state, stack)?.head(&requested_url)
    } else {
        let client = http_client(
            args.insecure,
            redirect_mode,
            unix_socket_path,
            engine_state,
            stack,
        )?;
        client.head(&requested_url)
    };

    request = request_set_timeout(args.timeout, request)?;
    request = request_add_authorization_header(args.user, args.password, request);
    request = request_add_custom_headers(args.headers, request)?;
    request = request_set_host_header(&requested_url, request);

    let (response, request_headers) =
        send_request_no_body(request, request_span, call.head, signals);
    let response = handle_transport_error(response, args.allow_errors)?;
    let Some(mut response) = response else {
        return Ok(transport_error_response(args.full, span));
    };
    check_response_redirection(redirect_mode, span, &response)?;

    if args.full {
        let request_flags = RequestFlags {
            // HEAD responses are header-only, so body handling is effectively a no-op.
            raw: true,
            full: true,
            allow_errors: args.allow_errors,
        };

        return request_handle_response(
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
        );
    }

    handle_response_status(
        &mut response,
        redirect_mode,
        &requested_url,
        span,
        args.allow_errors,
    )?;
    headers_to_nu(&extract_response_headers(&response), span)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(HttpHead)
    }
}
