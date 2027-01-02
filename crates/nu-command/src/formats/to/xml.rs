use crate::formats::nu_xml_format::{
    COLUMN_ATTRS_NAME, COLUMN_CONTENT_NAME, COLUMN_TAG_NAME, is_valid_xml_char,
};
use indexmap::IndexMap;
use nu_engine::command_prelude::*;
use nu_protocol::engine::named_flags::call_has_flag;

use quick_xml::{
    escape,
    events::{BytesEnd, BytesPI, BytesStart, BytesText, Event, attributes::Attribute},
    name::QName,
};
use std::{borrow::Cow, io::Cursor};

#[derive(Clone)]
pub struct ToXml;

impl Command for ToXml {
    fn name(&self) -> &str {
        "to xml"
    }

    fn signature(&self) -> Signature {
        Signature::build("to xml")
            .input_output_types(vec![(Type::record(), Type::String)])
            .named(
                "indent",
                SyntaxShape::Int,
                "Formats the XML text with the provided indentation setting.",
                Some('i'),
            )
            .switch(
                "partial-escape",
                "Only escape mandatory characters in text and attributes.",
                Some('p'),
            )
            .switch(
                "self-closed",
                "Output empty tags as self closing.",
                Some('s'),
            )
            .switch(
                "html",
                "Write HTML instead of XML, for example `<br>` without an end tag.",
                None,
            )
            .category(Category::Formats)
    }

    fn extra_description(&self) -> &str {
        r#"Every XML entry is represented via a record with tag, attribute and content fields.
To represent different types of entries different values must be written to this fields:
1. Tag entry: `{tag: <tag name> attributes: {<attr name>: "<string value>" ...} content: [<entries>]}`
2. Comment entry: `{tag: '!' attributes: null content: "<comment string>"}`
3. Processing instruction (PI): `{tag: '?<pi name>' attributes: null content: "<pi content string>"}`
4. Text: `{tag: null attributes: null content: "<text>"}`. Or as plain `<text>` instead of record.

Additionally any field which is: empty record, empty list or null, can be omitted.

With `--html`, elements such as `br` and `img` have no end tag, the text of `script` and `style` isn't
escaped, and an `html` element starts with `<!DOCTYPE html>`. Together with `query web --as-record`, this
can change parts of an HTML page."#
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Outputs an XML string representing the contents of this table.",
                example: "{tag: note attributes: {} content : [{tag: remember attributes: {} content : [{tag: null attributes: null content : Event}]}]} | to xml",
                result: Some(Value::test_string(
                    "<note><remember>Event</remember></note>",
                )),
            },
            Example {
                description: "When formatting xml null and empty record fields can be omitted and strings can be written without a wrapping record.",
                example: "{tag: note content : [{tag: remember content : [Event]}]} | to xml",
                result: Some(Value::test_string(
                    "<note><remember>Event</remember></note>",
                )),
            },
            Example {
                description: "Optionally, formats the text with a custom indentation setting.",
                example: "{tag: note content : [{tag: remember content : [Event]}]} | to xml --indent 3",
                result: Some(Value::test_string(
                    "<note>\n   <remember>Event</remember>\n</note>",
                )),
            },
            Example {
                description: "Produce less escaping sequences in resulting xml.",
                example: r#"{tag: note attributes: {a: "'qwe'\\"} content: ["\"'"]} | to xml --partial-escape"#,
                result: Some(Value::test_string(r#"<note a="'qwe'\">"'</note>"#)),
            },
            Example {
                description: "Save space using self-closed tags.",
                example: "{tag: root content: [[tag]; [a] [b] [c]]} | to xml --self-closed",
                result: Some(Value::test_string("<root><a/><b/><c/></root>")),
            },
            Example {
                description: "Write HTML.",
                example: "{tag: p content: ['one' {tag: br} 'two' {tag: script content: ['1 < 2']}]} | to xml --html",
                result: Some(Value::test_string(
                    "<p>one<br>two<script>1 < 2</script></p>",
                )),
            },
        ]
    }

    fn description(&self) -> &str {
        "Convert special record structure into .xml text."
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run(working_set.permanent(), stack, call, input)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let indent: Option<Spanned<i64>> = call.get_flag(engine_state, stack, "indent")?;
        if let Some(indent) = indent
            && indent.item < 0
        {
            return Err(ShellError::NeedsPositiveValue { span: indent.span });
        }
        let partial_escape = call_has_flag(call, stack, self, "partial-escape")?;
        let self_closed = call_has_flag(call, stack, self, "self-closed")?;

        let html = call_has_flag(call, stack, self, "html")?;
        // Added whitespace shows on the page, and HTML ignores the slash of `<p/>`.
        let other = [("indent", indent.is_some()), ("self-closed", self_closed)]
            .into_iter()
            .find_map(|(flag, set)| (html && set).then_some(flag));
        if let Some(other) = other {
            return Err(ShellError::IncompatibleParameters {
                left_message: "HTML".into(),
                left_span: call.get_flag_span(stack, "html").unwrap_or(head),
                right_message: format!("can't be written with `--{other}`"),
                right_span: call.get_flag_span(stack, other).unwrap_or(head),
            });
        }

        let job = Job::new(indent, partial_escape || html, self_closed, html);
        let input = input.try_expand_range()?;
        job.run(input, head)
    }
}

struct Job {
    writer: quick_xml::Writer<Cursor<Vec<u8>>>,
    partial_escape: bool,
    self_closed: bool,
    html: bool,
    /// The elements around the current one in lowercase, for `html`.
    parents: Vec<String>,
}

/// HTML elements that have no content and no end tag.
const VOID_ELEMENTS: [&str; 13] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];

/// HTML elements in which everything is text, without character references such as `&lt;`.
const RAW_TEXT_ELEMENTS: [&str; 6] = ["script", "style", "xmp", "iframe", "noembed", "noframes"];

/// HTML elements in which everything is text, with character references.
const TEXT_ELEMENTS: [&str; 2] = ["textarea", "title"];

impl Job {
    fn new(
        indent: Option<Spanned<i64>>,
        partial_escape: bool,
        self_closed: bool,
        html: bool,
    ) -> Self {
        let writer = indent.as_ref().map_or_else(
            || quick_xml::Writer::new(Cursor::new(Vec::new())),
            |p| quick_xml::Writer::new_with_indent(Cursor::new(Vec::new()), b' ', p.item as usize),
        );

        Self {
            writer,
            partial_escape,
            self_closed,
            html,
            parents: vec![],
        }
    }

    /// Whether the children of the current element are SVG or MathML, which have the rules of XML.
    fn in_foreign_content(&self) -> bool {
        #[derive(PartialEq)]
        enum Language {
            Html,
            Svg,
            MathMl,
        }
        use Language::*;

        let language = self.parents.iter().fold(Html, |language, tag| {
            match (language, tag.as_str()) {
                (Html, "svg") => Svg,
                (Html, "math") => MathMl,
                // These elements contain HTML again.
                (Svg, "foreignobject" | "desc" | "title") => Html,
                (MathMl, "mi" | "mo" | "mn" | "ms" | "mtext") => Html,
                (language, _) => language,
            }
        });
        language != Html
    }

    fn run(mut self, mut input: PipelineData, head: Span) -> Result<PipelineData, ShellError> {
        let content_type = match self.html {
            true => "text/html",
            false => "application/xml",
        };
        let metadata = input
            .take_metadata()
            .unwrap_or_default()
            .with_content_type(Some(content_type.into()));
        let value = input.into_value(head)?;

        let span = value.span();
        self.write_xml_entry(value, true).and_then(|_| {
            let b = self.writer.into_inner().into_inner();
            let s = if let Ok(s) = String::from_utf8(b) {
                s
            } else {
                return Err(ShellError::NonUtf8 { span: head });
            };
            // Check the whole document, including comments and processing instructions.
            if !self.html
                && let Some(c) = s.chars().find(|&c| !is_valid_xml_char(c))
            {
                return Err(ShellError::CantConvert {
                    to_type: "XML".into(),
                    from_type: "record".into(),
                    span,
                    help: Some(format!("U+{:04X} is not allowed in XML 1.0", c as u32)),
                });
            }
            Ok(Value::string(s, head).into_pipeline_data_with_metadata(Some(metadata)))
        })
    }

    fn add_attributes<'a>(
        &self,
        element: &mut BytesStart<'a>,
        attributes: &'a IndexMap<String, String>,
    ) {
        for (k, v) in attributes {
            if self.partial_escape {
                // Attribute::from re-escapes, so pre-escaped values must be set directly.
                element.push_attribute(Attribute {
                    key: QName(k.as_str()),
                    value: self.partial_escape_attribute(v),
                });
            } else {
                element.push_attribute((k.as_str(), v.as_str()));
            }
        }
    }

    fn partial_escape_attribute<'a>(&self, raw: &'a str) -> Cow<'a, str> {
        let mut escaped = String::new();
        let mut last = 0;
        for (idx, ch) in raw.char_indices() {
            let replacement = match ch {
                '<' => Some("&lt;"),
                '>' => Some("&gt;"),
                '&' => Some("&amp;"),
                '"' => Some("&quot;"),
                // XML readers normalize literal whitespace in attributes to spaces.
                '\t' if !self.html => Some("&#9;"),
                '\n' if !self.html => Some("&#10;"),
                '\r' if !self.html => Some("&#13;"),
                _ => None,
            };
            if let Some(replacement) = replacement {
                if escaped.is_empty() {
                    escaped.reserve(raw.len());
                }
                escaped.push_str(&raw[last..idx]);
                escaped.push_str(replacement);
                last = idx + ch.len_utf8();
            }
        }

        if escaped.is_empty() {
            Cow::Borrowed(raw)
        } else {
            escaped.push_str(&raw[last..]);
            Cow::Owned(escaped)
        }
    }

    fn write_xml_entry(&mut self, entry: Value, top_level: bool) -> Result<(), ShellError> {
        let entry_span = entry.span();
        let span = entry.span();

        // Allow using strings directly as content.
        // So user can write
        // {tag: a content: ['qwe']}
        // instead of longer
        // {tag: a content: [{content: 'qwe'}]}
        if let (Value::String { val, .. }, false) = (&entry, top_level) {
            return self.write_xml_text(val.as_str(), span);
        }

        if let Value::Record { val: record, .. } = &entry {
            if let Some(bad_column) = Self::find_invalid_column(record) {
                return Err(ShellError::CantConvert {
                    to_type: "XML".into(),
                    from_type: "record".into(),
                    span: entry_span,
                    help: Some(format!(
                        "Invalid column \"{bad_column}\" in xml entry. Only \"{COLUMN_TAG_NAME}\", \"{COLUMN_ATTRS_NAME}\" and \"{COLUMN_CONTENT_NAME}\" are permitted"
                    )),
                });
            }
            // If key is not found it is assumed to be nothing. This way
            // user can write a tag like {tag: a content: [...]} instead
            // of longer {tag: a attributes: {} content: [...]}
            let tag = record
                .get(COLUMN_TAG_NAME)
                .cloned()
                .unwrap_or_else(|| Value::nothing(entry_span));
            let attrs = record
                .get(COLUMN_ATTRS_NAME)
                .cloned()
                .unwrap_or_else(|| Value::nothing(entry_span));
            let content = record
                .get(COLUMN_CONTENT_NAME)
                .cloned()
                .unwrap_or_else(|| Value::nothing(entry_span));

            let content_span = content.span();
            let tag_span = tag.span();
            match (tag, attrs, content) {
                (Value::Nothing { .. }, Value::Nothing { .. }, Value::String { val, .. }) => {
                    // Strings can not appear on top level of document
                    if top_level {
                        return Err(ShellError::CantConvert {
                            to_type: "XML".into(),
                            from_type: entry.get_type().to_string(),
                            span: entry_span,
                            help: Some("Strings can not be a root element of document".into()),
                        });
                    }
                    self.write_xml_text(val.as_str(), content_span)
                }
                (Value::String { val: tag_name, .. }, attrs, children) => {
                    if self.html && top_level && tag_name.eq_ignore_ascii_case("html") {
                        // Browsers fall back to the rules of old pages without it.
                        self.writer
                            .write_event(Event::DocType(BytesText::from_escaped("html")))
                            .map_err(|err| IoError::new(err, entry_span, None))?;
                    }
                    self.write_tag_like(entry_span, tag_name, tag_span, attrs, children, top_level)
                }
                _ => Err(ShellError::CantConvert {
                    to_type: "XML".into(),
                    from_type: "record".into(),
                    span: entry_span,
                    help: Some("Tag missing or is not a string".into()),
                }),
            }
        } else {
            Err(ShellError::CantConvert {
                to_type: "XML".into(),
                from_type: entry.get_type().to_string(),
                span: entry_span,
                help: Some("Xml entry expected to be a record".into()),
            })
        }
    }

    fn find_invalid_column(record: &Record) -> Option<&String> {
        const VALID_COLS: [&str; 3] = [COLUMN_TAG_NAME, COLUMN_ATTRS_NAME, COLUMN_CONTENT_NAME];
        record
            .columns()
            .find(|col| !VALID_COLS.contains(&col.as_str()))
    }

    /// Convert record to tag-like entry: tag, PI, comment.
    fn write_tag_like(
        &mut self,
        entry_span: Span,
        tag: String,
        tag_span: Span,
        attrs: Value,
        content: Value,
        top_level: bool,
    ) -> Result<(), ShellError> {
        if tag == "!" {
            // Comments can not appear on top level of document
            if top_level {
                return Err(ShellError::CantConvert {
                    to_type: "XML".into(),
                    from_type: "record".into(),
                    span: entry_span,
                    help: Some("Comments can not be a root element of document".into()),
                });
            }

            self.write_comment(entry_span, attrs, content)
        } else if let Some(tag) = tag.strip_prefix('?') {
            // PIs can not appear on top level of document
            if top_level {
                return Err(ShellError::CantConvert {
                    to_type: "XML".into(),
                    from_type: Type::record().to_string(),
                    span: entry_span,
                    help: Some("PIs can not be a root element of document".into()),
                });
            }

            let content: String = match content {
                Value::String { val, .. } => val,
                Value::Nothing { .. } => "".into(),
                _ => {
                    return Err(ShellError::CantConvert {
                        to_type: "XML".into(),
                        from_type: Type::record().to_string(),
                        span: content.span(),
                        help: Some("PI content expected to be a string".into()),
                    });
                }
            };

            self.write_processing_instruction(entry_span, tag, attrs, content)
        } else {
            // Allow tag to have no attributes or content for short hand input
            // alternatives like {tag: a attributes: {} content: []}, {tag: a attributes: null
            // content: null}, {tag: a}. See to_xml_entry for more
            let attrs = match attrs {
                Value::Record { val, .. } => val.into_owned(),
                Value::Nothing { .. } => Record::new(),
                _ => {
                    return Err(ShellError::CantConvert {
                        to_type: "XML".into(),
                        from_type: attrs.get_type().to_string(),
                        span: attrs.span(),
                        help: Some("Tag attributes expected to be a record".into()),
                    });
                }
            };

            let content = match content {
                Value::List { vals, .. } => vals.into_owned(),
                Value::Nothing { .. } => Vec::new(),
                _ => {
                    return Err(ShellError::CantConvert {
                        to_type: "XML".into(),
                        from_type: content.get_type().to_string(),
                        span: content.span(),
                        help: Some("Tag content expected to be a list".into()),
                    });
                }
            };

            self.write_tag(entry_span, tag, tag_span, attrs, content)
        }
    }

    fn write_comment(
        &mut self,
        entry_span: Span,
        attrs: Value,
        content: Value,
    ) -> Result<(), ShellError> {
        match (attrs, content) {
            (Value::Nothing { .. }, Value::String { val, .. }) => {
                // Nothing in a comment can be escaped, so this text can't be written at all
                // An HTML comment that starts like this ends right away
                if self.html && (val.starts_with('>') || val.starts_with("->")) {
                    return Err(ShellError::CantConvert {
                        to_type: "HTML".into(),
                        from_type: "string".into(),
                        span: entry_span,
                        help: Some("Comments can not start with `>` or `->` in HTML".into()),
                    });
                }

                if val.contains("--") || val.ends_with('-') {
                    return Err(ShellError::CantConvert {
                        to_type: "XML".into(),
                        from_type: "string".into(),
                        span: entry_span,
                        help: Some("Comments can not contain `--` or end with `-`".into()),
                    });
                }

                if self.in_noscript() {
                    Self::check_raw_text(&val, "noscript", entry_span)?;
                }

                // Text in comments must NOT be escaped
                // https://www.w3.org/TR/xml/#sec-comments
                let comment_content = BytesText::from_escaped(val.as_str());
                self.writer
                    .write_event(Event::Comment(comment_content))
                    .map_err(|_| ShellError::CantConvert {
                        to_type: "XML".to_string(),
                        from_type: Type::record().to_string(),
                        span: entry_span,
                        help: Some("Failure writing comment to xml".into()),
                    })
            }
            (_, content) => Err(ShellError::CantConvert {
                to_type: "XML".into(),
                from_type: content.get_type().to_string(),
                span: entry_span,
                help: Some("Comment expected to have string content and no attributes".into()),
            }),
        }
    }

    fn write_processing_instruction(
        &mut self,
        entry_span: Span,
        tag: &str,
        attrs: Value,
        content: String,
    ) -> Result<(), ShellError> {
        if self.html {
            return Err(ShellError::CantConvert {
                to_type: "HTML".into(),
                from_type: Type::record().to_string(),
                span: entry_span,
                help: Some("HTML has no PIs".into()),
            });
        }

        if !matches!(attrs, Value::Nothing { .. }) {
            return Err(ShellError::CantConvert {
                to_type: "XML".into(),
                from_type: Type::record().to_string(),
                span: entry_span,
                help: Some("PIs do not have attributes".into()),
            });
        }

        // XML reserves the exact target "xml" in any case. Whitespace
        // would move part of the target into the instruction's data.
        if tag.is_empty()
            || tag.eq_ignore_ascii_case("xml")
            || tag.contains([' ', '\t', '\r', '\n'])
        {
            return Err(ShellError::CantConvert {
                to_type: "XML".into(),
                from_type: "string".into(),
                span: entry_span,
                help: Some(
                    "A PI target must be nonempty, contain no whitespace and not be 'xml'".into(),
                ),
            });
        }

        // Nothing in a PI can be escaped, and `?>` would end it early
        if tag.contains("?>") || content.contains("?>") {
            return Err(ShellError::CantConvert {
                to_type: "XML".into(),
                from_type: "string".into(),
                span: entry_span,
                help: Some("PIs can not contain `?>`".into()),
            });
        }

        let content_text = if content.is_empty() {
            tag.to_string()
        } else {
            format!("{tag} {content}")
        };
        // PI content must NOT be escaped
        // https://www.w3.org/TR/xml/#sec-pi
        let pi_content = BytesPI::new(content_text.as_str());

        self.writer
            .write_event(Event::PI(pi_content))
            .map_err(|_| ShellError::CantConvert {
                to_type: "XML".to_string(),
                from_type: Type::record().to_string(),
                span: entry_span,
                help: Some("Failure writing PI to xml".into()),
            })
    }

    fn write_tag(
        &mut self,
        entry_span: Span,
        tag: String,
        tag_span: Span,
        attrs: Record,
        children: Vec<Value>,
    ) -> Result<(), ShellError> {
        if tag.starts_with('!') || tag.starts_with('?') {
            return Err(ShellError::CantConvert {
                to_type: "XML".to_string(),
                from_type: Type::record().to_string(),
                span: tag_span,
                help: Some(format!(
                    "Incorrect tag name {tag}, tag name can not start with ! or ?"
                )),
            });
        }

        let html_element = self.html && !self.in_foreign_content();
        // HTML ignores the case of names.
        let lowercase = tag.to_ascii_lowercase();
        let void = html_element && VOID_ELEMENTS.contains(&&*lowercase);
        let skips_line_break =
            html_element && matches!(&*lowercase, "pre" | "textarea" | "listing");
        if void && !children.is_empty() {
            return Err(ShellError::CantConvert {
                to_type: "HTML".to_string(),
                from_type: Type::record().to_string(),
                span: entry_span,
                help: Some(format!("`{tag}` can't have content in HTML")),
            });
        }

        let self_closed = self.self_closed && children.is_empty();
        let attributes = Self::parse_attributes(attrs)?;
        let mut open_tag = BytesStart::new(tag.clone());
        self.add_attributes(&mut open_tag, &attributes);
        let open_tag_event = if self_closed {
            Event::Empty(open_tag)
        } else {
            Event::Start(open_tag)
        };

        self.writer
            .write_event(open_tag_event)
            .map_err(|_| ShellError::CantConvert {
                to_type: "XML".to_string(),
                from_type: Type::record().to_string(),
                span: entry_span,
                help: Some("Failure writing tag to xml".into()),
            })?;

        if void {
            return Ok(());
        }

        if skips_line_break
            && children
                .first()
                .and_then(text_of)
                .is_some_and(|text| text.starts_with('\n'))
        {
            // HTML ignores a line break right after these start tags.
            self.write_raw_text("\n", entry_span)?;
        }

        if html_element && let Some(text) = self.raw_text(&lowercase, &children, entry_span)? {
            self.write_raw_text(&text, entry_span)?;
        } else {
            self.parents.push(lowercase);
            children
                .into_iter()
                .try_for_each(|child| self.write_xml_entry(child, false))?;
            self.parents.pop();
        }

        if !self_closed {
            let close_tag_event = Event::End(BytesEnd::new(tag));
            self.writer
                .write_event(close_tag_event)
                .map_err(|_| ShellError::CantConvert {
                    to_type: "XML".to_string(),
                    from_type: Type::record().to_string(),
                    span: entry_span,
                    help: Some("Failure writing tag to xml".into()),
                })?;
        }
        Ok(())
    }

    /// The text to write into the HTML element `tag` as it is, or `None` if it has the usual content.
    fn raw_text(
        &self,
        tag: &str,
        children: &[Value],
        entry_span: Span,
    ) -> Result<Option<String>, ShellError> {
        let error = |span, help| ShellError::CantConvert {
            to_type: "HTML".into(),
            from_type: Type::record().to_string(),
            span,
            help: Some(help),
        };
        let raw = RAW_TEXT_ELEMENTS.contains(&tag);
        if let Some(child) = children.iter().find(|child| text_of(child).is_none()) {
            return if raw || TEXT_ELEMENTS.contains(&tag) {
                let help = format!("`{tag}` can only contain text in HTML");
                Err(error(child.span(), help))
            } else {
                Ok(None)
            };
        }
        // Browsers read `noscript` as raw text. If it contains elements, they have to be written as
        // usual, for browsers without scripts.
        if !raw && (tag != "noscript" || children.is_empty()) {
            return Ok(None);
        }

        // Nothing can be escaped here, and the end tag would end the element early.
        let text: String = children.iter().filter_map(text_of).collect();
        Self::check_raw_text(&text, tag, entry_span)?;
        if self.in_noscript() {
            Self::check_raw_text(&text, "noscript", entry_span)?;
        }
        Ok(Some(text))
    }

    /// Whether the current element is in a `noscript`, which ends at the first `</noscript` for a
    /// browser with scripts, even in a comment.
    fn in_noscript(&self) -> bool {
        self.html && self.parents.iter().any(|tag| tag == "noscript")
    }

    /// Fails if `text`, which can't be escaped, has the end tag of the element `tag` it is in.
    fn check_raw_text(text: &str, tag: &str, span: Span) -> Result<(), ShellError> {
        let end = format!("</{tag}");
        if !text.to_ascii_lowercase().contains(&end) {
            return Ok(());
        }
        Err(ShellError::CantConvert {
            to_type: "HTML".into(),
            from_type: Type::record().to_string(),
            span,
            help: Some(format!("The text of `{tag}` can't contain `{end}`")),
        })
    }

    fn parse_attributes(attrs: Record) -> Result<IndexMap<String, String>, ShellError> {
        let mut h = IndexMap::new();
        for (k, v) in attrs {
            if let Value::String { val, .. } = v {
                h.insert(k, val);
            } else {
                return Err(ShellError::CantConvert {
                    to_type: "XML".to_string(),
                    from_type: v.get_type().to_string(),
                    span: v.span(),
                    help: Some("Attribute value expected to be a string".into()),
                });
            }
        }
        Ok(h)
    }

    fn write_xml_text(&mut self, val: &str, span: Span) -> Result<(), ShellError> {
        if self.partial_escape {
            self.write_raw_text(&escape::partial_escape(val), span)
        } else {
            self.write_text_event(BytesText::new(val), span)
        }
    }

    /// Writes text that is escaped already, or must not be.
    fn write_raw_text(&mut self, val: &str, span: Span) -> Result<(), ShellError> {
        self.write_text_event(BytesText::from_escaped(val), span)
    }

    fn write_text_event(&mut self, text: BytesText, span: Span) -> Result<(), ShellError> {
        self.writer
            .write_event(Event::Text(text))
            .map_err(|_| ShellError::CantConvert {
                to_type: "XML".to_string(),
                from_type: Type::String.to_string(),
                span,
                help: Some("Failure writing string to xml".into()),
            })
    }
}

/// The text of an entry, or `None` if it is something else, such as an element.
fn text_of(entry: &Value) -> Option<&str> {
    let text = match entry {
        Value::Record { val, .. } if val.get(COLUMN_TAG_NAME).is_none_or(Value::is_nothing) => {
            val.get(COLUMN_CONTENT_NAME)?
        }
        entry => entry,
    };
    match text {
        Value::String { val, .. } => Some(val.as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod test {
    use nu_cmd_lang::eval_pipeline_without_terminal_expression;

    use crate::{Get, Metadata};

    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ToXml)
    }

    #[test]
    fn test_content_type_metadata() {
        let mut engine_state = Box::new(EngineState::new());
        let delta = {
            // Base functions that are needed for testing
            // Try to keep this working set small to keep tests running as fast as possible
            let mut working_set = StateWorkingSet::new(&engine_state);

            working_set.add_decl(Box::new(ToXml {}));
            working_set.add_decl(Box::new(Metadata {}));
            working_set.add_decl(Box::new(Get {}));

            working_set.render()
        };

        engine_state
            .merge_delta(delta)
            .expect("Error merging delta");

        let cmd = "{tag: note attributes: {} content : [{tag: remember attributes: {} content : [{tag: null attributes: null content : Event}]}]} | to xml | metadata | get content_type | $in";
        let result = eval_pipeline_without_terminal_expression(
            cmd,
            std::env::temp_dir().as_ref(),
            &mut engine_state,
        );
        assert_eq!(
            Value::test_string("application/xml"),
            result.expect("There should be a result")
        );
    }
}
