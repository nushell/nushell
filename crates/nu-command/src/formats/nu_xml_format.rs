pub const COLUMN_TAG_NAME: &str = "tag";
pub const COLUMN_ATTRS_NAME: &str = "attributes";
pub const COLUMN_CONTENT_NAME: &str = "content";

/// XML 1.0 Char production (https://www.w3.org/TR/xml/#charsets).
pub(crate) fn is_valid_xml_char(c: char) -> bool {
    !matches!(
        c,
        '\0'..='\x08' | '\x0B' | '\x0C' | '\x0E'..='\x1F' | '\u{FFFE}' | '\u{FFFF}'
    )
}
