use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use url::Url;

use super::query::{record_to_query_string, table_to_query_string};

// https://url.spec.whatwg.org/#fragment-percent-encode-set
const FRAGMENT_ENCODE_SET: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b'<').add(b'>').add(b'`');

// https://url.spec.whatwg.org/#path-percent-encode-set
// Leave % intact so encoded components from url parse round-trip.
const PATH_ENCODE_SET: &AsciiSet = &FRAGMENT_ENCODE_SET
    .add(b'#')
    .add(b'?')
    .add(b'^')
    .add(b'{')
    .add(b'}');

// https://url.spec.whatwg.org/#userinfo-percent-encode-set
const USERINFO_ENCODE_SET: &AsciiSet = &PATH_ENCODE_SET
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'=')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'|');

#[derive(Clone)]
pub struct UrlJoin;

impl Command for UrlJoin {
    fn name(&self) -> &str {
        "url join"
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("url join")
            .input_output_types(vec![(Type::record(), Type::String)])
            .category(Category::Network)
    }

    fn description(&self) -> &str {
        "Convert a record to a URL string."
    }

    fn extra_description(&self) -> &str {
        "A leading '#' in `fragment` is the delimiter. Both 'intro' and '#intro' produce '#intro'.
Use '##intro' for a fragment whose data starts with '#'.

`url parse` removes the delimiter, so `url parse | url join` drops one '#' when the fragment data starts with '#'.

`path` is percent-encoded, so '?' and '#' in it stay part of the path. Put a query in `query` or `params` and a fragment in `fragment`."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec![
            "scheme", "username", "password", "hostname", "port", "path", "query", "fragment",
        ]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Outputs a URL representing the contents of this record, `params` and `query` fields must be equivalent.",
                example: r#"{
        "scheme": "http",
        "username": "",
        "password": "",
        "host": "www.pixiv.net",
        "port": "",
        "path": "/member_illust.php",
        "query": "mode=medium&illust_id=99260204",
        "fragment": "",
        "params":
        {
            "mode": "medium",
            "illust_id": "99260204"
        }
    } | url join"#,
                result: Some(Value::test_string(
                    "http://www.pixiv.net/member_illust.php?mode=medium&illust_id=99260204",
                )),
            },
            Example {
                description: "Outputs a URL representing the contents of this record, \"exploding\" the list in `params` into multiple parameters.",
                example: r#"{
        "scheme": "http",
        "username": "user",
        "password": "pwd",
        "host": "www.pixiv.net",
        "port": "1234",
        "params": {a: ["one", "two"], b: "three"},
        "fragment": ""
    } | url join"#,
                result: Some(Value::test_string(
                    "http://user:pwd@www.pixiv.net:1234?a=one&a=two&b=three",
                )),
            },
            Example {
                description: "Outputs a URL representing the contents of this record.",
                example: r#"{
        "scheme": "http",
        "username": "user",
        "password": "pwd",
        "host": "www.pixiv.net",
        "port": "1234",
        "query": "test=a",
        "fragment": ""
    } | url join"#,
                result: Some(Value::test_string(
                    "http://user:pwd@www.pixiv.net:1234?test=a",
                )),
            },
            Example {
                description: "Outputs a URL representing the contents of this record.",
                example: r#"{
        "scheme": "http",
        "host": "www.pixiv.net",
        "port": "1234",
        "path": "user",
        "fragment": "frag"
    } | url join"#,
                result: Some(Value::test_string("http://www.pixiv.net:1234/user#frag")),
            },
            Example {
                description: "Use the first '#' as the delimiter and the second as part of the fragment.",
                example: "{scheme: 'https', host: 'example.org', path: '/docs', fragment: '##intro'} | url join",
                result: Some(Value::test_string("https://example.org/docs##intro")),
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;

        let output: Result<String, ShellError> = input
            .into_iter()
            .map(move |value| {
                let span = value.span();
                match value {
                    Value::Record { val, .. } => {
                        let url_components = val
                            .into_owned()
                            .into_iter()
                            .try_fold(UrlComponents::new(), |url, (k, v)| {
                                url.add_component(k, v, head, stack, engine_state)
                            });

                        url_components?.to_url(span)
                    }
                    Value::Error { error, .. } => Err(*error),
                    other => Err(ShellError::UnsupportedInput {
                        msg: "Expected a record from pipeline".to_string(),
                        input: "value originates from here".into(),
                        msg_span: head,
                        input_span: other.span(),
                    }),
                }
            })
            .collect();

        Ok(Value::string(output?, head).into_pipeline_data())
    }
}

/// Returns whether two query strings hold the same parameters once they are decoded, so that
/// `a%20b` and `a+b` count as the same value. A leading `?` is ignored.
///
/// Decoded values are only compared when both strings read back unchanged as the query of a URL.
/// Otherwise a raw `#`, whitespace or newline would pass here and then change the URL, so those
/// have to match exactly.
fn same_query(left: &str, right: &str) -> bool {
    let left = left.strip_prefix('?').unwrap_or(left);
    let right = right.strip_prefix('?').unwrap_or(right);
    // Why: `foo` isn't a special scheme. For `http` the `url` crate encodes a raw `'` in the
    // query, which would turn away queries like `ref='v1'` that `url parse` gives for other schemes.
    let reads_back = |query: &str| {
        Url::parse(&format!("foo://h?{query}")).is_ok_and(|url| url.query() == Some(query))
    };
    let decode = |query| serde_urlencoded::from_str::<Vec<(String, String)>>(query).ok();
    left == right || (reads_back(left) && reads_back(right) && decode(left) == decode(right))
}

#[derive(Default)]
struct UrlComponents {
    scheme: Option<String>,
    username: Option<String>,
    password: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    path: Option<String>,
    query: Option<String>,
    fragment: Option<String>,
    query_span: Option<Span>,
    params_span: Option<Span>,
}

impl UrlComponents {
    fn new() -> Self {
        Default::default()
    }

    pub fn add_component(
        self,
        key: String,
        value: Value,
        head: Span,
        stack: &Stack,
        engine_state: &EngineState,
    ) -> Result<Self, ShellError> {
        let value_span = value.span();
        if key == "port" {
            let port = match value {
                Value::String { val, .. } if val.trim().is_empty() => return Ok(self),
                Value::String { val, .. } => val.parse::<u16>().ok(),
                Value::Int { val, .. } => u16::try_from(val).ok(),
                Value::Error { error, .. } => return Err(*error),
                other => {
                    return Err(ShellError::IncompatibleParametersSingle {
                        msg: String::from(
                            "Port parameter should be an unsigned int or a string representing it",
                        ),
                        span: other.span(),
                    });
                }
            };
            return match port {
                Some(port) => Ok(Self {
                    port: Some(port),
                    ..self
                }),
                None => Err(ShellError::IncompatibleParametersSingle {
                    msg: String::from("Port parameter should be an integer from 0 to 65535"),
                    span: value_span,
                }),
            };
        }

        if key == "params" {
            let mut qs = match value {
                Value::Record { ref val, .. } => record_to_query_string(val, value_span, head)?,
                Value::List { ref vals, .. } => table_to_query_string(vals, value_span, head)?,
                Value::Error { error, .. } => return Err(*error),
                other => {
                    return Err(ShellError::IncompatibleParametersSingle {
                        msg: String::from("Key params has to be a record or a table"),
                        span: other.span(),
                    });
                }
            };

            qs = if !qs.trim().is_empty() {
                format!("?{qs}")
            } else {
                qs
            };

            if let Some(q) = &self.query
                && !same_query(q, &qs)
            {
                // if query is present it means that also query_span is set.
                return Err(ShellError::IncompatibleParameters {
                    left_message: format!("Mismatch, query string from params is: {qs}"),
                    left_span: value_span,
                    right_message: format!("instead query is: {q}"),
                    right_span: self.query_span.unwrap_or(value_span),
                });
            }

            // Keep the query as it was given, so `url parse | url join` keeps its encoding.
            return Ok(Self {
                query: Some(self.query.unwrap_or(qs)),
                params_span: Some(value_span),
                ..self
            });
        }

        // apart from port and params all other keys are strings.
        let s = value.coerce_into_string()?; // If value fails String conversion, just output this ShellError
        if !Self::check_empty_string_ok(&key, &s, value_span)? {
            return Ok(self);
        }
        match key.as_str() {
            "host" => Ok(Self {
                host: Some(s),
                ..self
            }),
            "scheme" => Ok(Self {
                scheme: Some(s),
                ..self
            }),
            "username" => Ok(Self {
                username: Some(s),
                ..self
            }),
            "password" => Ok(Self {
                password: Some(s),
                ..self
            }),
            "path" => Ok(Self {
                path: Some(if s.starts_with('/') {
                    s
                } else {
                    format!("/{s}")
                }),
                ..self
            }),
            "query" => {
                // `s` doesn't have its `?` yet, unlike the query string from params.
                if let Some(q) = self.query
                    && !same_query(&q, &format!("?{s}"))
                {
                    // if query is present it means that also params_span is set.
                    return Err(ShellError::IncompatibleParameters {
                        left_message: format!("Mismatch, query param is: ?{s}"),
                        left_span: value_span,
                        right_message: format!("instead query string from params is: {q}"),
                        right_span: self.params_span.unwrap_or(value_span),
                    });
                }

                Ok(Self {
                    query: Some(format!("?{s}")),
                    query_span: Some(value_span),
                    ..self
                })
            }
            "fragment" => Ok(Self {
                fragment: Some(if s.starts_with('#') {
                    s
                } else {
                    format!("#{s}")
                }),
                ..self
            }),
            _ => {
                nu_protocol::report_shell_error(
                    Some(stack),
                    engine_state,
                    &ShellError::Generic(GenericError::new(
                        format!("'{key}' is not a valid URL field"),
                        format!("remove '{key}' col from input record"),
                        value_span,
                    )),
                );
                Ok(self)
            }
        }
    }

    // Check if value is empty. If so, check if that is fine, i.e., not a required input
    fn check_empty_string_ok(key: &str, s: &str, value_span: Span) -> Result<bool, ShellError> {
        if !s.trim().is_empty() {
            return Ok(true);
        }
        match key {
            "host" => Err(ShellError::InvalidValue {
                valid: "a non-empty string".into(),
                actual: format!("'{s}'"),
                span: value_span,
            }),
            "scheme" => Err(ShellError::InvalidValue {
                valid: "a non-empty string".into(),
                actual: format!("'{s}'"),
                span: value_span,
            }),
            _ => Ok(false),
        }
    }

    pub fn to_url(&self, span: Span) -> Result<String, ShellError> {
        fn encode_userinfo(s: &str) -> percent_encoding::PercentEncode<'_> {
            utf8_percent_encode(s, USERINFO_ENCODE_SET)
        }
        let user_and_pwd = match (&self.username, &self.password) {
            (Some(usr), Some(pwd)) => format!("{}:{}@", encode_userinfo(usr), encode_userinfo(pwd)),
            (Some(usr), None) => format!("{}@", encode_userinfo(usr)),
            (None, Some(pwd)) => format!(":{}@", encode_userinfo(pwd)),
            (None, None) => String::from(""),
        };

        let scheme_result = match &self.scheme {
            Some(s) => Ok(s),
            None => Err(UrlComponents::generate_shell_error_for_missing_parameter(
                String::from("scheme"),
                span,
            )),
        };

        let host_result = match &self.host {
            Some(h) => Ok(h),
            None => Err(UrlComponents::generate_shell_error_for_missing_parameter(
                String::from("host"),
                span,
            )),
        };

        Ok(format!(
            "{}://{}{}{}{}{}{}",
            scheme_result?,
            user_and_pwd,
            host_result?,
            self.port
                .map(|p| format!(":{p}"))
                .as_deref()
                .unwrap_or_default(),
            utf8_percent_encode(self.path.as_deref().unwrap_or_default(), PATH_ENCODE_SET),
            self.query.as_deref().unwrap_or_default(),
            utf8_percent_encode(
                self.fragment.as_deref().unwrap_or_default(),
                FRAGMENT_ENCODE_SET
            )
        ))
    }

    fn generate_shell_error_for_missing_parameter(pname: String, span: Span) -> ShellError {
        ShellError::MissingParameter {
            param_name: pname,
            span,
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(UrlJoin)
    }
}
