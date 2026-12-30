pub(crate) mod eml;
pub(crate) mod ics;
pub(crate) mod ini;
pub(crate) mod plist;
pub(crate) mod vcf;

/// Unfolds content lines (RFC 5545 section 3.1, RFC 6350 section 3.2).
///
/// A line starting with a space or tab continues the previous one. Only the line break and that
/// first whitespace character are removed: any other whitespace around the fold is part of the value.
fn unfold_lines(input: &str) -> String {
    let mut unfolded = String::with_capacity(input.len());
    for (i, line) in input.lines().enumerate() {
        match line.strip_prefix([' ', '\t']) {
            Some(continuation) if i > 0 => unfolded.push_str(continuation),
            _ => {
                if i > 0 {
                    unfolded.push('\n');
                }
                unfolded.push_str(line.trim_start());
            }
        }
    }
    unfolded
}
