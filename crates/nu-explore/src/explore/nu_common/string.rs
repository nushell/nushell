use nu_table::string_truncate;

pub use nu_table::string_width;

pub fn truncate_str(text: &mut String, width: usize) {
    if width == 0 {
        text.clear();
    } else {
        if string_width(text) < width {
            return;
        }

        *text = string_truncate(text, width - 1);
        text.push('…');
    }
}

/// Convert a character index into the corresponding byte offset in `s`.
pub fn byte_index(s: &str, char_index: usize) -> usize {
    s.char_indices().nth(char_index).map_or(s.len(), |(i, _)| i)
}
