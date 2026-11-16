use nu_engine::{command_prelude::*, get_full_help};
use nu_protocol::shell_error::generic::GenericError;

use super::client::{RedirectMode, add_unix_socket_flag};
use super::{HttpDelete, HttpGet, HttpHead, HttpOptions, HttpPatch, HttpPost, HttpPut};

const METHODS: &[&str] = &["get", "head", "options", "delete", "post", "put", "patch"];

#[derive(Clone)]
pub struct Http;

impl Command for Http {
    fn name(&self) -> &str {
        "http"
    }

    fn signature(&self) -> Signature {
        let sig = Signature::build("http")
            .input_output_types(vec![(Type::Any, Type::Any)])
            .allow_variants_without_examples(true)
            // common to get more than help. Get by default
            .optional(
                "URL",
                SyntaxShape::String,
                "The URL to fetch the contents from.",
            )
            // post
            .optional(
                "data",
                SyntaxShape::Any,
                "The request body. For POST, PUT, and PATCH, required unless part of a pipeline.",
            )
            .param(
                Flag::new("method")
                    .arg(SyntaxShape::String)
                .desc("Select GET, HEAD, OPTIONS, DELETE, POST, PUT, or PATCH (case-insensitive). POST, PUT, and PATCH require a body; DELETE accepts one. GET, HEAD, and OPTIONS ignore piped input and reject a positional body. Piped `null` counts as no body; a piped body without --method is ignored for legacy GET selection.")
                    .completion(Completion::new_list(METHODS)),
            )
            .param(
                Flag::new("content-type")
                    .short('t')
                    .arg(SyntaxShape::Any)
                    .desc("The MIME type of the request body.")
                    .completion(Completion::new_list(&[
                        "application/json",
                        "application/x-www-form-urlencoded",
                        "multipart/form-data",
                    ])),
            )
            // common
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
                "raw",
                "Fetch contents as text rather than a table.",
                Some('r'),
            )
            .switch(
                "insecure",
                "Allow insecure server connections when using SSL.",
                Some('k'),
            )
            .switch(
                "full",
                "Returns the record, containing metainformation about the exchange in addition to \
                 the response.
                Returning record fields:
                - urls: list of url redirects this command had to make to get to the destination
                - headers.request: list of headers passed when doing the request
                - headers.response: list of received headers
                - body: the http body of the response
                - status: the http status of the response.",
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
                    .completion(Completion::new_list(RedirectMode::MODES)),
            )
            .category(Category::Network);
        add_unix_socket_flag(sig)
    }

    fn description(&self) -> &str {
        "Various commands for working with http methods."
    }

    fn extra_description(&self) -> &str {
        "Use one of the HTTP subcommands or --method to select a method."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec![
            "network", "fetch", "pull", "request", "download", "curl", "wget",
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let method: Option<Spanned<String>> = call.get_flag(engine_state, stack, "method")?;
        if let Some(method) = method {
            return run_with_method(engine_state, stack, call, input, method);
        }

        let url = call.opt::<Spanned<String>>(engine_state, stack, 0)?;
        let has_data = call.opt::<Value>(engine_state, stack, 1)?.is_some();

        // prefer stricter calls over aliasing with variables
        if let Some(Spanned { item: method, span }) = &url
            && let lower = method.to_lowercase()
            && METHODS.contains(&lower.as_str())
        {
            return Err(ShellError::Generic(
                GenericError::new(
                    "Invalid command construction",
                    format!(
                        "Using {lower:?} dynamically is bad command construction. You are providing it to the `url` positional argument of `http`"
                    ),
                    *span,
                )
                .with_help(format!("Prefer to use `http {lower}` directly, or use `http --method $method URL` for a dynamic method")),
            ));
        }

        match (url.is_some(), has_data) {
            (true, true) => HttpPost.run(engine_state, stack, call, input),
            (true, false) => HttpGet.run(engine_state, stack, call, input),
            (false, true) => Err(ShellError::NushellFailed {
                msg: (String::from("Default verb is get with a payload. Impossible state")),
            }),
            (false, false) => Ok(Value::string(
                get_full_help(self, engine_state, stack, call.head),
                call.head,
            )
            .into_pipeline_data()),
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Fetch a page; a URL alone performs a GET.",
                example: "http https://www.example.com",
                result: None,
            },
            Example {
                description: "Pass a body to perform a POST instead.",
                example: "http https://www.example.com/echo 'hello'",
                result: None,
            },
            Example {
                description: "Post JSON with an explicit content type.",
                example: r#"http --content-type application/json https://www.example.com/items '{"name": "nu"}'"#,
                result: None,
            },
            Example {
                description: "Send a custom header and read the body as text.",
                example: "http --headers {X-Api-Version: 2} --raw https://www.example.com/items",
                result: None,
            },
            Example {
                description: "Authenticate and give up after ten seconds.",
                example: "http --user myuser --password mypass --max-time 10sec https://www.example.com/private",
                result: None,
            },
            Example {
                description: "Select a request method from a variable.",
                example: "let method = 'put'; http --method $method https://www.example.com 'body'",
                result: None,
            },
            Example {
                description: "Send a JSON body from the pipeline with a selected method.",
                example: "{name: 'updated'} | to json | http --method patch https://www.example.com",
                result: None,
            },
        ]
    }
}

/// Reuse the dedicated commands so authentication, redirects, streaming, and
/// method-specific response handling stay consistent with the subcommands.
fn run_with_method(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    mut input: PipelineData,
    method: Spanned<String>,
) -> Result<PipelineData, ShellError> {
    let method_name = method.item.to_ascii_lowercase();
    let command: &dyn Command = match method_name.as_str() {
        "get" => &HttpGet,
        "head" => &HttpHead,
        "options" => &HttpOptions,
        "delete" => &HttpDelete,
        "post" => &HttpPost,
        "put" => &HttpPut,
        "patch" => &HttpPatch,
        _ => {
            return Err(ShellError::Generic(
                GenericError::new(
                    "Unsupported HTTP method",
                    format!("Unsupported HTTP method {:?}", method.item),
                    method.span,
                )
                .with_help(format!("Supported methods: {}", METHODS.join(", "))),
            ));
        }
    };

    if !call.has_positional_args(stack, 0) {
        return Err(ShellError::MissingParameter {
            param_name: "URL".into(),
            span: call.head,
        });
    }

    let positional_body = call.opt::<Value>(engine_state, stack, 1)?;
    // Wrapper functions commonly pipe an optional body. GET, HEAD, and OPTIONS
    // ignore pipeline input like their dedicated commands; only an explicit
    // positional body is rejected. A null positional is no body.
    if matches!(method_name.as_str(), "get" | "head" | "options") {
        if positional_body.is_some() {
            return Err(ShellError::Generic(GenericError::new(
                format!(
                    "HTTP {} does not accept a request body",
                    method_name.to_ascii_uppercase()
                ),
                "Remove the body or select POST, PUT, PATCH, or DELETE",
                method.span,
            )));
        }
        input = PipelineData::empty();
        return command.run(engine_state, stack, call, input);
    }

    // `http delete` accepts --data rather than a second positional argument.
    // Adapt the generic command's positional body into the piped-body path,
    // with the same precedence over pipeline input as POST/PUT/PATCH.
    if method_name == "delete" {
        if let Some(data) = positional_body {
            input = data.into_pipeline_data();
        } else if matches!(input, PipelineData::ListStream(..)) {
            return Err(ShellError::Generic(GenericError::new(
                "HTTP DELETE cannot send a list stream as a request body",
                "Convert the stream to text, JSON, or bytes before piping it to HTTP DELETE",
                input.span().unwrap_or(call.head),
            )));
        }
    }

    if input.is_nothing() {
        input = PipelineData::empty();
    }

    command.run(engine_state, stack, call, input)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Http)
    }
}
