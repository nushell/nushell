//! Reading sequences, groups, flags and holes using the shared [`Reader`].

use super::{Level, ends_word, is_commented_out_parameter, is_name_byte};
use crate::parse_shape_specs::Reader;
use nu_protocol::{
    Branch, Element, ElementKind, FlagSpec, FlagValue, Group, Hole, ParseError, Repeat, Sequence,
    Span, Spanned, SpellingPart, SyntaxShape,
};

impl Reader<'_, '_> {
    /// Read alternatives up to `close` (or the end): branches separated by `|`.
    pub(super) fn parse_sequence(&mut self, close: Option<u8>, level: Level) -> Sequence {
        let start = self.pos;
        let mut branches = vec![self.parse_branch(close, level)];
        let mut pipes = vec![];
        while self.peek() == Some(b'|') {
            pipes.push(self.span(self.pos, self.pos + 1));
            self.pos += 1;
            branches.push(self.parse_branch(close, level));
        }
        Sequence {
            branches,
            pipes,
            span: self.span(start, self.pos),
        }
    }

    fn parse_branch(&mut self, close: Option<u8>, level: Level) -> Branch {
        let mut elements: Vec<Element> = vec![];
        self.skip_trivia();
        let start = self.pos;
        loop {
            match self.peek() {
                None | Some(b'|') => break,
                Some(byte) if Some(byte) == close => break,
                Some(byte @ (b')' | b']')) => {
                    let what = format!("unexpected `{}`", byte as char);
                    self.invalid(&what, "nothing to close here", self.pos, self.pos + 1, "");
                    self.pos += 1;
                }
                _ => {
                    let before = self.pos;
                    if let Some(element) = self.parse_element(level) {
                        elements.push(element);
                    }
                    if self.pos == before {
                        self.pos += 1;
                    }
                }
            }
            let comments = self.skip_trivia();
            if let Some(element) = elements.last_mut() {
                for (comment, standalone) in comments {
                    if standalone && is_commented_out_parameter(&comment) {
                        continue;
                    }
                    if !element.description.is_empty() {
                        element.description.push('\n');
                    }
                    element.description.push_str(&comment);
                }
            }
        }
        let span = match (elements.first(), elements.last()) {
            (Some(first), Some(last)) => Span::new(first.span.start, last.span.end),
            _ => self.span(start, start),
        };
        Branch { elements, span }
    }

    pub(super) fn parse_element(&mut self, level: Level) -> Option<Element> {
        let start = self.pos;
        let kind = match self.peek()? {
            b'(' => self.parse_group(level),
            b'[' => ElementKind::Group(Box::new(Group {
                body: self.parse_bracketed(),
                repeat: Repeat::Once,
                repeat_span: None,
            })),
            b'"' | b'\'' | b'`' => self.parse_quoted_element()?,
            b'$' => {
                self.pos += 1;
                let (name_start, name_end) = self.read_name();
                if name_start == name_end {
                    self.invalid(
                        "Expected a hole name after `$`",
                        "back-reference without a name",
                        start,
                        self.pos,
                        "`$name` matches the text the earlier hole `name` matched",
                    );
                    return None;
                }
                ElementKind::BackRef(self.spanned(name_start, name_end))
            }
            b'.' if self.rest().starts_with(b"...") => self.parse_rest_hole(level)?,
            b'-' if self.rest().starts_with(b"--") && ends_word(self.peek_at(self.pos + 2)) => {
                self.pos += 2;
                if level != Level::Extern {
                    self.invalid(
                        "A bare `--` in a sequence",
                        "write the literal as `\"--\"`",
                        start,
                        self.pos,
                        "a bare `--` is the terminator of an extern's positionals",
                    );
                    return None;
                }
                ElementKind::Terminator
            }
            b'-' | b'+' | b'/' => ElementKind::Flag(Box::new(self.parse_flag(None)?)),
            b'=' => {
                // A default value with no parameter before it: reported once, value skipped.
                let span = self.span(start, start + 1);
                self.working_set
                    .error(ParseError::Expected("parameter or flag", span));
                self.pos += 1;
                self.skip_spaces();
                self.skip_word();
                return None;
            }
            byte if is_name_byte(byte) => self.parse_named(level),
            byte => {
                let what = format!("Unexpected `{}` in a sequence", byte as char);
                while !ends_word(self.peek()) {
                    self.pos += 1;
                }
                self.invalid(
                    &what,
                    "not a literal, hole, flag or group",
                    start,
                    self.pos,
                    "literals are quoted: `\"@\"`",
                );
                return None;
            }
        };
        Some(Element {
            kind,
            span: self.span(start, self.pos),
            description: String::new(),
        })
    }

    /// A `[ … ]` at the current position, as a sequence.
    pub(crate) fn parse_bracketed(&mut self) -> Sequence {
        let open = self.pos;
        self.pos += 1;
        let body = self.parse_sequence(Some(b']'), Level::Nested);
        self.expect_closer(open, b']');
        body
    }

    fn expect_closer(&mut self, open: usize, closer: u8) {
        if self.peek() == Some(closer) {
            self.pos += 1;
        } else {
            let open_span = self.span(open, open + 1);
            let end = self.span(self.pos, self.pos);
            let closer = if closer == b')' { ")" } else { "]" };
            self.working_set
                .error(ParseError::unclosed(closer, open_span, end));
        }
    }

    fn parse_group(&mut self, level: Level) -> ElementKind {
        let open = self.pos;
        self.pos += 1;
        let inner = match level {
            Level::Extern | Level::ExternGroup => Level::ExternGroup,
            Level::Nested => Level::Nested,
        };
        let body = self.parse_sequence(Some(b')'), inner);
        self.expect_closer(open, b')');
        let repeat = match self.peek() {
            Some(b'?') => Repeat::Optional,
            Some(b'*') => Repeat::ZeroOrMore,
            Some(b'+') => Repeat::OneOrMore,
            _ => Repeat::Once,
        };
        let repeat_span = (repeat != Repeat::Once).then(|| {
            self.pos += 1;
            self.span(self.pos - 1, self.pos)
        });
        ElementKind::Group(Box::new(Group {
            body,
            repeat,
            repeat_span,
        }))
    }

    /// A quoted literal, or a quoted flag spelling followed by `:` (`"-c:<stream>": string`).
    fn parse_quoted_element(&mut self) -> Option<ElementKind> {
        let start = self.pos;
        let (text, contents_start, contents_end) = self.read_quoted()?;
        if matches!(self.peek(), Some(b':' | b'*')) && text.starts_with(['-', '+', '/']) {
            return Some(ElementKind::Flag(Box::new(
                self.parse_flag(Some((contents_start, contents_end)))?,
            )));
        }
        if text.is_empty() {
            self.invalid("An empty literal", "matches nothing", start, self.pos, "");
            return None;
        }
        Some(ElementKind::Literal(text))
    }

    fn parse_rest_hole(&mut self, level: Level) -> Option<ElementKind> {
        let start = self.pos;
        self.pos += 3;
        let (name_start, name_end) = self.read_name();
        if name_start == name_end {
            self.invalid(
                "Expected a name after `...`",
                "rest without a name",
                start,
                self.pos,
                "",
            );
            return None;
        }
        if level == Level::Nested {
            self.invalid(
                "A rest parameter inside a sequence",
                "only in an extern body",
                start,
                name_end,
                "a repeated part of a sequence is written `( … )*`",
            );
        }
        let name = self.spanned(name_start, name_end);
        let parsed = self.parse_annotation();
        Some(ElementKind::Hole(Hole {
            name: Some(name),
            optional: false,
            rest: true,
            shape: parsed.item,
            shape_span: parsed.span,
        }))
    }

    /// `: TYPE` after a name, or `any` when there is none; then any default value, which an
    /// `extern` ignores as a signature does.
    fn parse_annotation(&mut self) -> Spanned<SyntaxShape> {
        let parsed = if self.peek() == Some(b':') {
            self.pos += 1;
            self.skip_whitespace();
            self.parse_shape(true)
        } else {
            Spanned {
                item: SyntaxShape::Any,
                span: self.span(self.pos, self.pos),
            }
        };
        self.skip_default_value();
        parsed
    }

    /// Skip ` = value` after a parameter, which an `extern` accepts and ignores as a signature
    /// does, reporting a second default.
    fn skip_default_value(&mut self) {
        let mut defaults = 0;
        loop {
            let save = self.pos;
            self.skip_spaces();
            if defaults > 0 && self.peek() == Some(b':') {
                // A type after the default: reported, and skipped with its type.
                let span = self.span(self.pos, self.pos + 1);
                self.working_set.error(ParseError::Expected("type", span));
                self.pos += 1;
                self.skip_spaces();
                self.skip_word();
                return;
            }
            if self.peek() != Some(b'=') {
                self.pos = save;
                return;
            }
            let equals = self.pos;
            self.pos += 1;
            self.skip_spaces();
            self.skip_word();
            defaults += 1;
            if defaults == 2 {
                let span = self.span(equals, equals + 1);
                self.working_set.error(ParseError::LabeledErrorWithHelp {
                    error: "A positional parameter or flag can have at most one default value."
                        .into(),
                    label: "extra default value".into(),
                    help: "remove the extra default value".into(),
                    span,
                });
            }
        }
    }

    /// Skip one value word, with its quotes and brackets.
    fn skip_word(&mut self) {
        while !ends_word(self.peek()) {
            match self.peek() {
                Some(b'"' | b'\'' | b'`') => {
                    self.pos = self.quote_end(self.pos).unwrap_or(self.src.len())
                }
                Some(b'(' | b'[' | b'{') => {
                    self.pos = self.closing(self.pos).unwrap_or(self.src.len())
                }
                _ => self.pos += 1,
            }
        }
    }

    /// A word starting with a name: `name: TYPE`, or at the top of an extern a positional, or
    /// elsewhere an anonymous hole of the type the word names.
    fn parse_named(&mut self, level: Level) -> ElementKind {
        let start = self.pos;
        let (name_start, name_end) = self.read_name();
        let optional = self.peek() == Some(b'?');
        let typed = self.peek_at(self.pos + usize::from(optional)) == Some(b':');
        if level != Level::Extern && !typed {
            self.pos = start;
            let parsed = self.parse_shape(true);
            return ElementKind::Hole(Hole {
                name: None,
                optional: false,
                rest: false,
                shape: parsed.item,
                shape_span: parsed.span,
            });
        }
        if optional {
            self.pos += 1;
            if level != Level::Extern {
                self.invalid(
                    "An optional hole inside a sequence",
                    "`?` only makes an extern's positional optional",
                    name_start,
                    self.pos,
                    "an optional part of a sequence is written `( … )?`",
                );
            }
        }
        let name = self.spanned(name_start, name_end);
        let parsed = self.parse_annotation();
        ElementKind::Hole(Hole {
            name: Some(name),
            optional,
            rest: false,
            shape: parsed.item,
            shape_span: parsed.span,
        })
    }

    /// A flag: its spelling (already quoted, or read here), then `: TYPE`, `: ...TYPE` or
    /// `: [name: T, value: U]`.
    fn parse_flag(&mut self, quoted: Option<(usize, usize)>) -> Option<FlagSpec> {
        let (spelling_start, spelling_end) = match quoted {
            Some(bounds) => bounds,
            None => {
                let start = self.pos;
                while let Some(byte) = self.peek() {
                    match byte {
                        b'<' | b'[' | b'(' => {
                            self.pos = self.closing(self.pos).unwrap_or(self.src.len())
                        }
                        b':' => break,
                        _ if ends_word(Some(byte)) => break,
                        _ => self.pos += 1,
                    }
                }
                (start, self.pos)
            }
        };
        let (mut flag, untyped) = self.parse_spelling(spelling_start, spelling_end)?;
        flag.span = self.span(
            quoted.map_or(spelling_start, |(start, _)| start - 1),
            quoted.map_or(spelling_end, |(_, end)| end + 1),
        );
        flag.quoted = quoted.is_some();
        // `"-c:<stream: string>"*`: markers after a quoted spelling.
        if quoted.is_some() && self.peek() == Some(b'*') {
            flag.repeatable = Some(self.span(self.pos, self.pos + 1));
            self.pos += 1;
        }

        // `--long (-s)`, the short alternative written apart.
        let save = self.pos;
        self.skip_spaces();
        if flag.short.is_none()
            && flag.leading_text().starts_with("--")
            && self.rest().starts_with(b"(-")
            && self.peek_at(self.pos + 3) == Some(b')')
        {
            let letter = self.src[self.pos + 2] as char;
            flag.short = Some(Spanned {
                item: letter,
                span: self.span(self.pos + 2, self.pos + 3),
            });
            self.pos += 4;
        } else {
            self.pos = save;
        }

        if self.peek() == Some(b':') {
            self.pos += 1;
            self.skip_whitespace();
            flag.value = if self.rest().starts_with(b"...") {
                self.pos += 3;
                FlagValue::Variadic(self.parse_shape(true))
            } else if self.peek() == Some(b'[') && self.is_word_list(self.pos) {
                self.parse_word_list()
            } else {
                FlagValue::Value(self.parse_shape(true))
            };
        }
        self.skip_default_value();

        // A hole without a type of its own is the value, typed after `:`.
        match (
            untyped.as_slice(),
            std::mem::replace(&mut flag.value, FlagValue::Switch),
        ) {
            ([], value) => flag.value = value,
            ([index], FlagValue::Value(parsed)) => {
                if let Some(SpellingPart::Hole(hole)) = flag.spelling.get_mut(*index) {
                    hole.shape = parsed.item;
                    hole.shape_span = parsed.span;
                }
                flag.value = FlagValue::Glued { hole: *index };
            }
            ([_], _) => self.invalid(
                "A glued value needs a type",
                "this spelling's hole is the value",
                spelling_start,
                spelling_end,
                "give its type after the spelling, `-I<dir>: directory`, or give the hole a type \
                 of its own to read the value from the next word: `\"-c:<s: string>\": T`",
            ),
            (_, _) => self.invalid(
                "Several holes without a type in one spelling",
                "only one can be the value",
                spelling_start,
                spelling_end,
                "type the others where they are written: `<name: TYPE>`",
            ),
        }
        Some(flag)
    }

    /// Read the parts and markers of a flag spelling between `start` and `end`, with the
    /// indices of the holes written without a type.
    fn parse_spelling(&mut self, start: usize, end: usize) -> Option<(FlagSpec, Vec<usize>)> {
        let mut flag = FlagSpec {
            spelling: vec![],
            span: self.span(start, end),
            quoted: false,
            short: None,
            negatable: None,
            optional_attached: None,
            repeatable: None,
            value: FlagValue::Switch,
        };
        let mut text_start = start;
        let mut text: Vec<u8> = vec![];
        let mut untyped = vec![];
        let flush =
            |reader: &Self, flag: &mut FlagSpec, text: &mut Vec<u8>, from: usize, to: usize| {
                if !text.is_empty() {
                    flag.spelling.push(SpellingPart::Text(Spanned {
                        item: String::from_utf8_lossy(text).into_owned(),
                        span: reader.span(from, to),
                    }));
                    text.clear();
                }
            };
        let mut at = start;
        while at < end {
            let byte = self.src[at];
            let close = |open: u8, close: u8| {
                (open == byte)
                    .then(|| self.src[at..end].iter().position(|b| *b == close))
                    .flatten()
                    .map(|offset| at + offset)
            };
            match byte {
                b'[' => {
                    let Some(close) = close(b'[', b']') else {
                        self.invalid("Unclosed `[` in a flag spelling", "", at, end, "");
                        return None;
                    };
                    let after_leader = text == b"--" && flag.spelling.is_empty();
                    flush(self, &mut flag, &mut text, text_start, at);
                    let marker = &self.src[at + 1..close];
                    let span = self.span(at, close + 1);
                    if marker == b"no-" && after_leader {
                        flag.negatable = Some(span);
                    } else if marker == b"=" {
                        flag.optional_attached = Some(span);
                    } else {
                        self.invalid(
                            "Unknown marker in a flag spelling",
                            "not `[no-]` or `[=]`",
                            at,
                            close + 1,
                            "`--[no-]name` declares a negatable flag, `--name[=]: T` an optional `=`-attached value",
                        );
                    }
                    at = close + 1;
                }
                b'<' => {
                    let Some(close) = self.closing(at).filter(|close| *close <= end) else {
                        self.invalid("Unclosed `<` in a flag spelling", "", at, end, "");
                        return None;
                    };
                    flush(self, &mut flag, &mut text, text_start, at);
                    let (hole, typed) = self.parse_spelling_hole(at, close)?;
                    if !typed {
                        untyped.push(flag.spelling.len());
                    }
                    flag.spelling.push(SpellingPart::Hole(hole));
                    at = close;
                    text_start = at;
                }
                b'(' => {
                    let Some(close) = close(b'(', b')') else {
                        self.invalid("Unclosed `(` in a flag spelling", "", at, end, "");
                        return None;
                    };
                    flush(self, &mut flag, &mut text, text_start, at);
                    let inner = &self.src[at + 1..close];
                    match inner {
                        [b'-', letter] if letter.is_ascii_graphic() => {
                            flag.short = Some(Spanned {
                                item: *letter as char,
                                span: self.span(at + 2, close),
                            });
                        }
                        _ => self.invalid(
                            "Expected a short flag in `( )`",
                            "",
                            at,
                            close + 1,
                            "a long flag's short form is written `--long(-s)`",
                        ),
                    }
                    at = close + 1;
                }
                b'*' => {
                    flush(self, &mut flag, &mut text, text_start, at);
                    flag.repeatable = Some(self.span(at, at + 1));
                    at += 1;
                }
                _ => {
                    if text.is_empty() {
                        text_start = at;
                    }
                    text.push(byte);
                    at += 1;
                }
            }
        }
        flush(self, &mut flag, &mut text, text_start, at);

        let leader_ok = matches!(flag.spelling.first(), Some(SpellingPart::Text(text)) if text.item.len() > 1 || text.item == "+" || flag.spelling.len() > 1);
        if !leader_ok {
            self.invalid(
                "Expected a flag name",
                "a flag is spelled `--name`, `-n`, `-name`, `+name` or `/NAME`",
                start,
                end,
                "",
            );
            return None;
        }
        Some((flag, untyped))
    }

    /// The hole `<name>` or `<name: TYPE>` between `open` and `end` (just past the `>`) in a
    /// spelling, and whether it has a type of its own.
    fn parse_spelling_hole(&mut self, open: usize, end: usize) -> Option<(Hole, bool)> {
        let resume = self.pos;
        self.pos = open + 1;
        let (name_start, name_end) = self.read_name();
        let name = self.spanned(name_start, name_end);
        self.skip_spaces();
        let parsed = if self.peek() == Some(b':') {
            self.pos += 1;
            self.skip_whitespace();
            Some(self.parse_shape(true))
        } else {
            None
        };
        self.skip_whitespace();
        let well_formed = name_start < name_end && self.pos + 1 == end;
        self.pos = resume;
        if !well_formed {
            self.invalid(
                "Expected `<name>` or `<name: TYPE>` in a flag spelling",
                "",
                open,
                end,
                "a glued value is written like a man page: `-I<dir>: directory`",
            );
            return None;
        }
        let typed = parsed.is_some();
        let parsed = parsed.unwrap_or_else(|| Spanned {
            item: SyntaxShape::Any,
            span: self.span(name_end, name_end),
        });
        let hole = Hole {
            name: Some(name),
            optional: false,
            rest: false,
            shape: parsed.item,
            shape_span: parsed.span,
        };
        Some((hole, typed))
    }

    /// Whether the `[ … ]` at `open` is a flag's fixed run of words: named holes separated by
    /// commas, as in a signature (`--arg: [name: string, value: string]`). Any other bracketed
    /// value is a sequence read inside one word.
    fn is_word_list(&self, open: usize) -> bool {
        let Some(end) = self.closing(open) else {
            return false;
        };
        let mut depth = 0usize;
        let mut at = open + 1;
        let mut comma = false;
        while at < end - 1 {
            match self.src[at] {
                b'"' | b'\'' | b'`' if depth == 0 => return false,
                b'(' | b'[' | b'<' => depth += 1,
                b')' | b']' | b'>' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => comma = true,
                b'|' if depth == 0 => return false,
                _ => {}
            }
            at += 1;
        }
        comma
    }

    /// `[name: T, value: U]` after a flag.
    fn parse_word_list(&mut self) -> FlagValue {
        let open = self.pos;
        let body = self.parse_bracketed();
        let mut holes = vec![];
        for branch in body.branches {
            for element in branch.elements {
                match element.kind {
                    ElementKind::Hole(hole)
                        if hole.name.is_some() && !hole.rest && !hole.optional =>
                    {
                        holes.push(hole)
                    }
                    _ => self.invalid(
                        "Expected a named hole in a flag's words",
                        "",
                        element.span.start - self.base,
                        element.span.end - self.base,
                        "each word of `--arg: [name: T, value: U]` is a named hole",
                    ),
                }
            }
        }
        if holes.is_empty() {
            self.invalid("A flag with no words", "", open, self.pos, "");
        }
        FlagValue::Words(holes)
    }
}
