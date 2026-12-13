//! Reading sequences, groups, flags and holes using the shared [`Reader`].

use super::{
    Level, ends_word, find_spread_type, is_commented_out_parameter, is_name_byte,
    sequence_of_type_alias, spread_kind_error,
};
use crate::parse_shape_specs::Reader;
use nu_protocol::{
    Branch, Element, ElementKind, FlagSpec, FlagValue, Group, Hole, OptionalValue, ParseError,
    Repeat, Sequence, Span, Spanned, SpellingPart, SyntaxShape, engine::TypeUse,
};

/// Extract a single non-whitespace, non-control character after a leading `-` (`-s`, `-α`).
fn short_flag_char(bytes: &[u8]) -> Option<char> {
    let rest = std::str::from_utf8(bytes).ok()?.strip_prefix('-')?;
    let mut chars = rest.chars();
    let ch = chars.next()?;
    (chars.next().is_none() && !ch.is_whitespace() && !ch.is_control() && ch != ')').then_some(ch)
}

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
            words: level == Level::Params,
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
                    let what = format!("unexpected `{}`", char::from(byte));
                    self.invalid(&what, "nothing to close here", self.pos, self.pos + 1, "");
                    self.pos += 1;
                }
                _ => {
                    let before = self.pos;
                    if let Some(element) = self.parse_element(level) {
                        elements.push(element);
                    }
                    if self.pos == before {
                        self.advance_char();
                    }
                }
            }
            let comments = self.skip_trivia();
            if let Some(element) = elements.last_mut() {
                for (comment, standalone) in comments {
                    if !(standalone && is_commented_out_parameter(&comment)) {
                        if !element.description.is_empty() {
                            element.description.push('\n');
                        }
                        element.description.push_str(&comment);
                    }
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
            b'[' if level == Level::Params => {
                self.parse_bracketed();
                self.invalid(
                    "A word's shape where a parameter goes",
                    "the shape of a word has no name to go with",
                    start,
                    self.pos,
                    "give it a name, `name: [ … ]`",
                );
                return None;
            }
            b'[' => {
                let body = self.parse_bracketed();
                self.reject_trailing_completer(
                    "a bracketed sequence",
                    "attach `@source` to the typed holes inside `[ … ]` instead",
                );
                ElementKind::Group(Box::new(Group {
                    body,
                    repeat: Repeat::Once,
                    repeat_span: None,
                }))
            }
            b'"' | b'\'' | b'`' => self.parse_quoted_element(level)?,
            b'.' if self.rest().starts_with(b"...") => self.parse_rest_hole(level)?,
            b'-' if self.rest().starts_with(b"--") && ends_word(self.peek_at(self.pos + 2)) => {
                self.pos += 2;
                if level == Level::Word {
                    self.invalid(
                        "A bare `--` in a word",
                        "write the literal as `\"--\"`",
                        start,
                        self.pos,
                        "a bare `--` is the terminator of an extern's positionals",
                    );
                    return None;
                }
                ElementKind::Terminator
            }
            b'-' | b'+' | b'/' if level == Level::Params => {
                ElementKind::Flag(Box::new(self.parse_flag(None)?))
            }
            b'-' | b'+' | b'/' => {
                self.skip_word();
                self.invalid(
                    "A flag inside a word",
                    "a flag is a word of its own",
                    start,
                    self.pos,
                    "quote the text of a word, `\"-x\"`; a list of parameters is written in \
                     parentheses, `type name = ( … )`",
                );
                return None;
            }
            b'=' => {
                let span = self.span(start, start + 1);
                self.working_set
                    .error(ParseError::Expected("parameter or flag", span));
                self.pos += 1;
                self.skip_spaces();
                self.skip_word();
                return None;
            }
            byte if is_name_byte(byte) => self.parse_named(level),
            _ => {
                let ch = String::from_utf8_lossy(self.rest())
                    .chars()
                    .next()
                    .unwrap_or(char::REPLACEMENT_CHARACTER);
                let what = format!("Unexpected `{ch}` in a sequence");
                self.skip_word();
                if self.pos == start {
                    self.advance_char();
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

    /// A `[ … ]` at the current position: the shape of one word.
    pub(crate) fn parse_bracketed(&mut self) -> Sequence {
        self.parse_enclosed(b']', Level::Word)
    }

    /// A `( … )` at the current position that lists parameters, as a `type` does that is spread
    /// into an extern or reads several words.
    pub(crate) fn parse_parameters(&mut self) -> Sequence {
        self.parse_enclosed(b')', Level::Params)
    }

    fn parse_enclosed(&mut self, closer: u8, level: Level) -> Sequence {
        let open = self.pos;
        self.pos += 1;
        let body = self.parse_sequence(Some(closer), level);
        self.expect_closer(open, closer);
        body
    }

    fn expect_closer(&mut self, open: usize, closer: u8) {
        if self.peek() == Some(closer) {
            self.pos += 1;
        } else {
            let open_span = self.span(open, open + 1);
            let end = self.span(self.pos, self.pos);
            self.working_set.error(ParseError::unclosed(
                if closer == b')' { ")" } else { "]" },
                open_span,
                end,
            ));
        }
    }

    fn parse_group(&mut self, level: Level) -> ElementKind {
        let body = self.parse_enclosed(b')', level);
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
        self.reject_trailing_completer(
            "a group",
            "attach `@source` to the typed holes inside `( … )` instead",
        );
        ElementKind::Group(Box::new(Group {
            body,
            repeat,
            repeat_span,
        }))
    }

    /// A quoted literal, or a quoted flag spelling (`"-c:<stream>": string`). Among parameters,
    /// a quoted word that begins with dashes and a name is a flag, as it is unquoted
    /// (`"--graph:factored"`); inside a word, quoted text is the text.
    fn parse_quoted_element(&mut self, level: Level) -> Option<ElementKind> {
        let start = self.pos;
        let (text, contents_start, contents_end) = self.read_quoted()?;
        let spelled = text.starts_with(['-', '+', '/'])
            && !text.trim_start_matches(['-', '+', '/']).is_empty();
        if spelled && level == Level::Params {
            return Some(ElementKind::Flag(Box::new(
                self.parse_flag(Some((contents_start, contents_end)))?,
            )));
        }
        self.reject_trailing_completer(
            "a quoted literal",
            "literals match fixed text; use `name: string@source` for completed values",
        );
        if text.is_empty() {
            self.invalid(
                "An empty literal",
                "matches nothing",
                start,
                self.pos,
                "a part that may be left out is `( … )?`, and an empty word is a `string`",
            );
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
        if self.peek() != Some(b':') {
            let name_bytes = self.src()[name_start..name_end].to_vec();
            let spread_span = self.span(start, name_end);
            if let Some(id) = find_spread_type(self.working_set, &name_bytes) {
                let predecl = self
                    .working_set
                    .is_type_predeclared(id)
                    .then(|| {
                        self.working_set
                            .find_type_predecls(&name_bytes)
                            .find(|(predecl_id, _)| *predecl_id == id)
                    })
                    .flatten();
                let words = level == Level::Params;
                if let Some((_, def_span)) = predecl {
                    self.working_set.record_forward_type_ref(
                        id,
                        TypeUse::Spread { words },
                        spread_span,
                        def_span,
                    );
                } else if sequence_of_type_alias(self.working_set, id)
                    .is_some_and(|sequence| sequence.words != words)
                {
                    let name = String::from_utf8_lossy(&name_bytes).into_owned();
                    self.working_set
                        .error(spread_kind_error(&name, spread_span, words));
                }
                if self.peek() == Some(b'@') {
                    self.reject_trailing_completer(
                        "a `...type` spread",
                        "attach `@source` to the typed holes inside the `type` instead",
                    );
                } else if !ends_word(self.peek()) {
                    let trail_start = self.pos;
                    self.skip_word();
                    self.invalid(
                        "Unexpected trailing characters after `...type` spread",
                        "spreads take no modifiers or annotations",
                        trail_start,
                        self.pos,
                        "write `...type-name` on its own, or `...rest: TYPE` for a rest parameter",
                    );
                }
                return Some(ElementKind::Spread(Spanned {
                    item: id,
                    span: spread_span,
                }));
            }
        }
        if level == Level::Word {
            self.invalid(
                "A rest parameter inside a word",
                "only among parameters",
                start,
                name_end,
                "a repeated part of a sequence is written `( … )*`",
            );
        }
        let name = self.spanned(name_start, name_end);
        let (parsed, _) = self.parse_annotation("parameter", "name");
        Some(ElementKind::Hole(Hole {
            name: Some(name),
            optional: false,
            rest: true,
            shape: parsed.item,
            shape_span: parsed.span,
        }))
    }

    /// `: TYPE` after a name, or `any` when there is none, and whether a default value follows,
    /// which makes a positional one that may be left out, as in a signature.
    fn parse_annotation(&mut self, kind: &str, example: &str) -> (Spanned<SyntaxShape>, bool) {
        let parsed = if self.peek() == Some(b':') {
            self.pos += 1;
            self.skip_whitespace();
            self.parse_type(true)
        } else {
            let empty_span = self.span(self.pos, self.pos);
            self.reject_untyped_completer(kind, example);
            Spanned {
                item: SyntaxShape::Any,
                span: empty_span,
            }
        };
        let defaulted = self.skip_default_value();
        (parsed, defaulted)
    }

    fn reject_untyped_completer(&mut self, kind: &str, example: &str) {
        if self.peek() == Some(b'@') {
            let at = self.pos;
            self.skip_completer_token();
            self.invalid(
                "A `@source` goes after `: TYPE`",
                &format!("missing {kind} type before `@`"),
                at,
                self.pos,
                &format!("give the {kind} a type first, e.g. `{example}: string@source`"),
            );
        }
    }

    /// Skip ` = value` after a parameter, which an `extern` takes as a signature does: a flag with
    /// one takes a value, and a positional may be left out. Reports a second default, and says
    /// whether there was one.
    fn skip_default_value(&mut self) -> bool {
        let mut defaults = 0;
        loop {
            let save = self.pos;
            self.skip_spaces();
            if defaults > 0 && self.peek() == Some(b':') {
                let span = self.span(self.pos, self.pos + 1);
                self.working_set.error(ParseError::Expected("type", span));
                self.pos += 1;
                self.skip_spaces();
                self.skip_word();
                return true;
            }
            if self.peek() != Some(b'=') {
                self.pos = save;
                return defaults > 0;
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
    pub(crate) fn skip_word(&mut self) {
        while !ends_word(self.peek()) {
            match self.peek() {
                Some(b'"' | b'\'' | b'`' | b'(' | b'[' | b'{' | b'<') => {
                    self.pos = self.end_or_report(self.pos)
                }
                _ => self.advance_char(),
            }
        }
    }

    /// A word starting with a name: `name: TYPE`, or among parameters an untyped positional,
    /// or inside a word an anonymous hole of the type the word names.
    fn parse_named(&mut self, level: Level) -> ElementKind {
        let start = self.pos;
        let (name_start, name_end) = self.read_name();
        let optional = self.peek() == Some(b'?');
        let typed = self.peek_at(self.pos + usize::from(optional)) == Some(b':');
        if level == Level::Word && !typed {
            self.pos = start;
            let parsed = self.parse_type(true);
            // A `type` declared further on is checked once the block is parsed.
            if let SyntaxShape::TypeRef(id) = parsed.item {
                let name = self.src()[name_start..name_end].to_vec();
                let def_span = (self.working_set.find_type_predecls(&name))
                    .find_map(|(predecl, span)| (predecl == id).then_some(span));
                if let Some(def_span) = def_span {
                    (self.working_set).record_forward_type_ref(
                        id,
                        TypeUse::Part,
                        parsed.span,
                        def_span,
                    );
                }
            }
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
            if level == Level::Word {
                self.invalid(
                    "An optional hole inside a word",
                    "`?` makes a parameter optional",
                    name_start,
                    self.pos,
                    "an optional part of a word is written `( … )?`",
                );
            }
        }
        let name = self.spanned(name_start, name_end);
        let (parsed, defaulted) = self.parse_annotation("parameter", "name");
        ElementKind::Hole(Hole {
            name: Some(name),
            optional: optional || (defaulted && level == Level::Params),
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
                        b'<' | b'[' | b'(' => self.pos = self.end_or_report(self.pos),
                        b':' | b'@' => break,
                        _ if ends_word(Some(byte)) => break,
                        _ => self.pos += 1,
                    }
                }
                (start, self.pos)
            }
        };
        let (mut flag, untyped) = self.parse_spelling(spelling_start, spelling_end)?;
        flag.span = self.span(
            quoted.map_or(spelling_start, |(s, _)| s.saturating_sub(1)),
            quoted.map_or(spelling_end, |(_, e)| e + 1),
        );
        flag.quoted = quoted.is_some();
        if quoted.is_some() && self.peek() == Some(b'?') {
            flag.optional = Some(Spanned {
                item: OptionalValue::Next,
                span: self.span(self.pos, self.pos + 1),
            });
            self.pos += 1;
        }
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
            && let Some(end) = self.closing(self.pos)
            && let Some(ch) = short_flag_char(&self.src()[self.pos + 1..end - 1])
        {
            flag.short = Some(Spanned {
                item: ch,
                span: self.span(self.pos + 2, end - 1),
            });
            self.pos = end;
        } else {
            // Other spellings written apart would be a group of flags that must all be given.
            if self.rest().starts_with(b"(-")
                && let Some(end) = self.closing(self.pos)
                && !matches!(self.src().get(end), Some(b'?' | b'*' | b'+'))
                && self.src()[self.pos + 1..end - 1]
                    .split(|b| b.is_ascii_whitespace() || *b == b',')
                    .filter(|word| !word.is_empty())
                    .all(|word| word.starts_with(b"-") && !word.contains(&b':'))
            {
                self.invalid(
                    "Other spellings written apart from their flag",
                    "this is a group of flags that must all be given",
                    self.pos,
                    end,
                    "write a flag's other spellings right after it, `--long(-s --alt)`, and a \
                     comma before a group",
                );
            }
            self.pos = save;
        }
        if self.peek() == Some(b':') {
            self.pos += 1;
            self.skip_whitespace();
            flag.value = if self.rest().starts_with(b"...") {
                self.pos += 3;
                FlagValue::Variadic(self.parse_type(true))
            } else if self.peek() == Some(b'(') {
                let (words, ends_options) = self.parse_word_list();
                flag.ends_options = ends_options;
                words
            } else {
                FlagValue::Value(self.parse_type(true))
            };
        } else {
            self.reject_untyped_completer("flag value", "--flag");
        }
        // A flag with a default value takes a value, as one of a `def` does.
        if self.skip_default_value()
            && matches!(flag.value, FlagValue::Switch)
            && untyped.is_empty()
        {
            let at = self.span(self.pos, self.pos);
            flag.value = FlagValue::Value(Spanned {
                item: SyntaxShape::Any,
                span: at,
            });
        }
        // `--seed=: int`: a spelling that ends in `=`, or quoted in `:`, takes its value attached
        // so, as `--seed=5`. The value is a hole after it, named as the flag is, or `value` where
        // a hole of the spelling names the flag (`"--<opt: T>=": U`). A switch keeps its spelling
        // whole: `"--langversion:?"`.
        let joined = matches!(flag.spelling.last(), Some(SpellingPart::Text(t)) if t.item.ends_with(['=', ':']));
        if untyped.is_empty()
            && joined
            && !matches!(flag.value, FlagValue::Switch)
            && (flag.spelling.len() > 1 || !flag.name().is_empty())
        {
            // The other spellings' parentheses split the text before the value in two.
            while let [.., SpellingPart::Text(a), SpellingPart::Text(b)] = flag.spelling.as_slice()
            {
                let text = Spanned {
                    item: format!("{}{}", a.item, b.item),
                    span: a.span.merge(b.span),
                };
                flag.spelling.truncate(flag.spelling.len() - 2);
                flag.spelling.push(SpellingPart::Text(text));
            }
            let name = Some(flag.name())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "value".into());
            let span = self.span(spelling_start, spelling_end);
            match std::mem::replace(&mut flag.value, FlagValue::Switch) {
                FlagValue::Value(parsed) => {
                    flag.spelling.push(SpellingPart::Hole(Hole {
                        name: Some(Spanned { item: name, span }),
                        optional: false,
                        rest: false,
                        shape: parsed.item,
                        shape_span: parsed.span,
                    }));
                    flag.value = FlagValue::Glued {
                        hole: flag.spelling.len() - 1,
                    };
                }
                _ => self.invalid(
                    "A value attached to a flag is one word, with a type",
                    "this spelling takes its value attached",
                    spelling_start,
                    spelling_end,
                    "give its type after the spelling: `--seed=: int` reads `--seed=5`",
                ),
            }
            return Some(flag);
        }
        // The value attached after `=` is written after the spelling, not as a hole in it.
        if let [index] = untyped.as_slice()
            && *index + 1 == flag.spelling.len()
            && let Some(SpellingPart::Text(before)) =
                index.checked_sub(1).map(|i| &flag.spelling[i])
            && before.item.ends_with(['=', ':'])
        {
            self.invalid(
                "A hole for a value attached after `=`",
                "the value goes after the spelling",
                spelling_start,
                spelling_end,
                "write `--name=: TYPE`, as the program writes `--name=VALUE`",
            );
        }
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
            _ => self.invalid(
                "Several holes without a type in one spelling",
                "only one can be the value",
                spelling_start,
                spelling_end,
                "type the others where they are written: `<name: TYPE>`",
            ),
        }
        Some(flag)
    }

    /// The spellings written in a flag's parentheses between `start` and `end`, apart by spaces
    /// or commas: the first one-letter `-s` is its short form, and the others are aliases
    /// (`--hotkey-file(--hf)`, `--screen-mode(-sm)`, `--fixed-strings(-F -s --string-mode)`).
    fn parse_flag_aliases(&mut self, flag: &mut FlagSpec, start: usize, end: usize) {
        let mut at = start;
        while at < end {
            let byte = self.src()[at];
            if byte.is_ascii_whitespace() || byte == b',' {
                at += 1;
                continue;
            }
            let from = at;
            while at < end && !self.src()[at].is_ascii_whitespace() && self.src()[at] != b',' {
                at += 1;
            }
            let word = &self.src()[from..at];
            let short = short_flag_char(word).filter(|_| flag.short.is_none());
            if let Some(ch) = short {
                flag.short = Some(Spanned {
                    item: ch,
                    span: self.span(from + 1, at),
                });
            } else if word.len() > 1 && matches!(word[0], b'-' | b'+' | b'/') {
                flag.aliases.push(self.spanned(from, at));
            } else {
                self.invalid(
                    "Expected a spelling of the flag in `( )`",
                    "",
                    from,
                    at,
                    "a flag's other spellings are written `--long(-s --alias)`",
                );
            }
        }
    }

    /// Read the parts and markers of a flag spelling between `start` and `end`, with the
    /// indices of the holes written without a type.
    fn parse_spelling(&mut self, start: usize, end: usize) -> Option<(FlagSpec, Vec<usize>)> {
        let mut flag = FlagSpec {
            spelling: vec![],
            span: self.span(start, end),
            quoted: false,
            short: None,
            aliases: vec![],
            negation: None,
            optional: None,
            repeatable: None,
            value: FlagValue::Switch,
            ends_options: None,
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
        let find_close = |reader: &Self, at: usize, close: u8| {
            reader.src()[at..end]
                .iter()
                .position(|b| *b == close)
                .map(|offset| at + offset)
        };
        let mut at = start;
        while at < end {
            match self.src()[at] {
                b'[' => {
                    let Some(close) = find_close(self, at, b']') else {
                        self.invalid("Unclosed `[` in a flag spelling", "", at, end, "");
                        return None;
                    };
                    let after_leader = text == b"--" && flag.spelling.is_empty();
                    flush(self, &mut flag, &mut text, text_start, at);
                    let span = self.span(at, close + 1);
                    let marker = &self.src()[at + 1..close];
                    if marker == b"=" {
                        flag.optional = Some(Spanned {
                            item: OptionalValue::Attached,
                            span,
                        });
                    } else if after_leader
                        && marker
                            .last()
                            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'-')
                    {
                        let prefix = self.spanned(at + 1, close);
                        flag.negation = Some(Spanned { span, ..prefix });
                    } else {
                        self.invalid(
                            "Unknown marker in a flag spelling",
                            "not a negation, `[no-]`, or `[=]`",
                            at,
                            close + 1,
                            "`--[no-]name` declares a negatable flag, \
                             `--name[=]: T` an optional `=`-attached value",
                        );
                    }
                    at = close + 1;
                }
                b'<' => {
                    let Some(close) = self.closing(at).filter(|c| *c <= end) else {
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
                    let Some(close) = find_close(self, at, b')') else {
                        self.invalid("Unclosed `(` in a flag spelling", "", at, end, "");
                        return None;
                    };
                    flush(self, &mut flag, &mut text, text_start, at);
                    self.parse_flag_aliases(&mut flag, at + 1, close);
                    at = close + 1;
                }
                b'*' => {
                    flush(self, &mut flag, &mut text, text_start, at);
                    flag.repeatable = Some(self.span(at, at + 1));
                    at += 1;
                }
                // `--bin?: T`: a `?` after a name, last but for `*`, makes the value optional
                // (`-?` alone is a flag named `?`).
                b'?' if (at + 1 == end || self.src()[at + 1] == b'*')
                    && (!flag.spelling.is_empty()
                        || text.iter().any(|b| !matches!(b, b'-' | b'+' | b'/'))) =>
                {
                    flush(self, &mut flag, &mut text, text_start, at);
                    flag.optional = Some(Spanned {
                        item: OptionalValue::Next,
                        span: self.span(at, at + 1),
                    });
                    at += 1;
                }
                byte => {
                    if text.is_empty() {
                        text_start = at;
                    }
                    text.push(byte);
                    at += 1;
                }
            }
        }
        flush(self, &mut flag, &mut text, text_start, at);
        let leader_ok = matches!(
            flag.spelling.first(),
            Some(SpellingPart::Text(t)) if t.item.len() > 1 || t.item == "+" || flag.spelling.len() > 1
        );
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
        let parsed = (self.peek() == Some(b':')).then(|| {
            self.pos += 1;
            self.skip_whitespace();
            self.parse_type(true)
        });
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
        Some((
            Hole {
                name: Some(name),
                optional: false,
                rest: false,
                shape: parsed.item,
                shape_span: parsed.span,
            },
            typed,
        ))
    }

    /// The words a flag takes, written as the parameters they are: `--arg: (name: T, value: U)`,
    /// `--callers-of: (pattern: T, depth?: int)`, `--cmd: (script: path, ...args: string)`, and
    /// where a `--` among them ends the options, `--run: (main: string, --, ...args: string)` or
    /// `-b: (--, script: path, ...args: string)`: a rest then takes the words that are left.
    fn parse_word_list(&mut self) -> (FlagValue, Option<Span>) {
        let open = self.pos;
        let body = self.parse_parameters();
        let mut holes: Vec<Hole> = vec![];
        let mut ends_options = None;
        for element in body.branches.into_iter().flat_map(|branch| branch.elements) {
            let (start, end) = (
                element.span.start.saturating_sub(self.base),
                element.span.end.saturating_sub(self.base),
            );
            let follows = |hole: &Hole| {
                holes
                    .last()
                    .is_none_or(|last: &Hole| hole_after(last, hole))
            };
            match element.kind {
                // Options end where a `--` is, before the rest that takes the words after it.
                ElementKind::Terminator if ends_options.is_none() => {
                    ends_options = Some(element.span);
                }
                ElementKind::Hole(hole) if hole.name.is_some() && !follows(&hole) => {
                    self.invalid(
                        "A word a flag must have after one it may leave out",
                        "",
                        start,
                        end,
                        "the words a flag may leave out come last, and a rest after them: \
                         `(pattern: T, depth?: int, ...more: T)`",
                    );
                }
                ElementKind::Hole(hole) if hole.name.is_some() => holes.push(hole),
                _ => self.invalid(
                    "Expected a parameter in a flag's words",
                    "",
                    start,
                    end,
                    "each word of `--arg: (name: T, value: U)` is a parameter",
                ),
            }
        }
        if holes.is_empty() {
            self.invalid("A flag with no words", "", open, self.pos, "");
        }
        if let Some(span) = ends_options
            && holes.last().is_none_or(|hole| !hole.rest)
        {
            self.working_set.error(ParseError::InvalidSequence(
                "A `--` among a flag's words with no rest after it".into(),
                span,
                "nothing takes the words after it".into(),
                Some("end the words with a rest: `(--, ...args: T)`".into()),
            ));
        }
        (FlagValue::Words(holes), ends_options)
    }
}

/// Whether `hole` may come after `last` among a flag's words: one that must be given after those
/// that must, one that may be left out after any but a rest, and a rest last.
fn hole_after(last: &Hole, hole: &Hole) -> bool {
    !last.rest && (hole.optional || hole.rest || !last.optional)
}
