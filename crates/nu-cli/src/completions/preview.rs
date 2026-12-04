//! A plain-text preview of a path: what a directory holds, or how a file begins. The language
//! server shows it beside a path it completes.

use nu_table::{NuTable, TableTheme, TextStyle};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
};

/// Entries of a directory a preview lists at most.
const ENTRIES: usize = 200;
/// Lines of a file a preview shows at most.
const LINES: usize = 200;
/// Bytes of a file read for its preview at most, so a huge file costs little.
const HEAD: u64 = 64 * 1024;

/// A plain-text preview of the directory or file at `path`, at most `width`
/// columns wide: a directory's first entries drawn as a table, or a file's
/// first lines. Empty when `path` is neither, or is a file that is not text.
/// The rows carry no styling, so a client that is not a terminal can show them.
pub fn preview_path(path: &Path, width: u16) -> Vec<String> {
    filesystem(path, usize::from(width).max(16))
        .unwrap_or_default()
        .iter()
        .map(|row| nu_utils::strip_ansi_unlikely(row).into_owned())
        .collect()
}

/// The preview of `path` when it is a directory or a file.
fn filesystem(path: &Path, width: usize) -> Option<Vec<String>> {
    if path.is_dir() {
        Some(directory(path, width))
    } else if path.is_file() {
        Some(file(path, width))
    } else {
        None
    }
}

/// The first entries of `dir`: directories first, then files, by name, as
/// `(is a directory, name, size)`.
fn entries(dir: &Path) -> Vec<(bool, String, u64)> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<(bool, String, u64)> = read
        .filter_map(Result::ok)
        .take(ENTRIES * 4)
        .map(|entry| {
            let metadata = entry.metadata().ok();
            let is_dir = metadata.as_ref().is_some_and(fs::Metadata::is_dir);
            let size = metadata.as_ref().map_or(0, fs::Metadata::len);
            (
                is_dir,
                entry.file_name().to_string_lossy().into_owned(),
                size,
            )
        })
        .collect();
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    entries.truncate(ENTRIES);
    entries
}

/// A directory's entries as a plain table.
fn directory(dir: &Path, width: usize) -> Vec<String> {
    let rows = entries(dir)
        .into_iter()
        .map(|(is_dir, name, size)| {
            let kind = if is_dir { "dir" } else { "file" };
            let size = if is_dir {
                String::new()
            } else {
                human_size(size)
            };
            vec![name, kind.to_owned(), size]
        })
        .collect();
    table(&["name", "type", "size"], rows, width)
}

/// The first lines of `file`, or nothing for one that is not text.
fn file(file: &Path, width: usize) -> Vec<String> {
    let Ok(handle) = fs::File::open(file) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for line in BufReader::new(std::io::Read::take(handle, HEAD))
        .lines()
        .take(LINES)
    {
        let Ok(line) = line else {
            // Not UTF-8: a binary file previews as nothing.
            return Vec::new();
        };
        let line = line.replace('\t', "    ");
        lines.push(
            nu_utils::strip_ansi_unlikely(&line)
                .chars()
                .take(width)
                .collect(),
        );
    }
    lines
}

/// `rows` under `header` as a rounded Nushell table cut to `width`.
fn table(header: &[&str], rows: Vec<Vec<String>>, width: usize) -> Vec<String> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut table = NuTable::new(rows.len() + 1, header.len());
    for (column, name) in header.iter().enumerate() {
        table.insert((0, column), (*name).to_owned());
    }
    for (row, cells) in rows.into_iter().enumerate() {
        for (column, cell) in cells.into_iter().enumerate() {
            table.insert((row + 1, column), cell.replace(['\n', '\r'], " "));
        }
    }
    table.set_theme(TableTheme::rounded());
    table.set_structure(false, true, false);
    table.set_header_style(TextStyle::default_header());
    table.set_trim(nu_protocol::TrimStrategy::Truncate {
        suffix: Some("…".into()),
    });
    table
        .draw(width)
        .map(|drawn| drawn.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// `bytes` the way `ls` shows a size.
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1000.0 && unit < UNITS.len() - 1 {
        size /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_lists_its_entries_directories_first() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::create_dir(dir.path().join("sub")).expect("sub dir");
        fs::write(dir.path().join("a.txt"), "hello").expect("file");
        let rows = directory(dir.path(), 60).join("\n");
        let sub = rows.find("sub").expect("lists the directory");
        let file = rows.find("a.txt").expect("lists the file");
        assert!(sub < file, "{rows}");
    }

    #[test]
    fn a_binary_file_previews_as_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("blob");
        fs::write(&path, [0xff, 0xfe, 0x00, 0x80]).expect("file");
        assert!(file(&path, 60).is_empty());
    }

    #[test]
    fn sizes_read_like_ls() {
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(2_300), "2.3 kB");
    }
}
