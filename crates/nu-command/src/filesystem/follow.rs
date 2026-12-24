use nu_protocol::{Signals, Span, shell_error::bridge::ShellErrorBridge};
use same_file::Handle;
use std::{
    fs::File,
    io::{self, Read, Seek},
    path::PathBuf,
    thread,
    time::Duration,
};

/// How often to look for new data, and so how long an interrupt can go unnoticed.
const INTERVAL: Duration = Duration::from_millis(100);

/// Reads a file and then waits for more data, until interrupted.
///
/// Like `tail -F`, this keeps following the path: it starts over if the file is truncated, and goes
/// on with the new file if another one takes its place, as when logs are rotated.
pub struct FollowReader {
    file: Handle,
    path: PathBuf,
    position: u64,
    /// Whether the file has ever told its size. Files in `/proc` always say 0, so for them that
    /// doesn't mean that the file was truncated.
    has_size: bool,
    signals: Signals,
    span: Span,
}

impl FollowReader {
    pub fn new(file: File, path: PathBuf, signals: Signals, span: Span) -> io::Result<Self> {
        Ok(Self {
            file: Handle::from_file(file)?,
            path,
            position: 0,
            has_size: false,
            signals,
            span,
        })
    }

    fn read_more(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.file.as_file_mut().read(buf)?;
        self.position += read as u64;
        if read > 0 && !self.has_size {
            self.has_size = self.size()? > 0;
        }
        Ok(read)
    }

    fn size(&self) -> io::Result<u64> {
        Ok(self.file.as_file().metadata()?.len())
    }

    /// The file that has taken the place of the open one, if any. While the path is missing, the
    /// open file is still the one to follow.
    fn replacement(&self) -> Option<Handle> {
        Handle::from_path(&self.path)
            .ok()
            .filter(|file| *file != self.file)
    }
}

impl Read for FollowReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            self.signals.check(&self.span).map_err(ShellErrorBridge)?;

            let read = self.read_more(buf)?;
            if read > 0 {
                return Ok(read);
            }

            if let Some(file) = self.replacement() {
                // Something can have been written between the last read and the replacement.
                let read = self.read_more(buf)?;
                if read > 0 {
                    return Ok(read);
                }
                self.file = file;
                self.position = 0;
                self.has_size = false;
            } else if self.has_size && self.size()? < self.position {
                self.file.as_file_mut().rewind()?;
                self.position = 0;
            } else {
                thread::sleep(INTERVAL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::Write,
        sync::{Arc, atomic::AtomicBool},
    };

    fn follow(path: &std::path::Path) -> (FollowReader, Signals) {
        let signals = Signals::new(Arc::new(AtomicBool::new(false)));
        let file = File::open(path).expect("open");
        let reader = FollowReader::new(file, path.into(), signals.clone(), Span::test_data());
        (reader.expect("follow"), signals)
    }

    fn next(reader: &mut FollowReader) -> String {
        let mut buf = [0; 64];
        let read = reader.read(&mut buf).expect("read");
        String::from_utf8_lossy(&buf[..read]).into_owned()
    }

    #[test]
    fn starts_over_when_truncated() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("log");
        fs::write(&path, "long text")?;
        let (mut reader, _) = follow(&path);
        assert_eq!(next(&mut reader), "long text");

        fs::write(&path, "short")?;
        assert_eq!(next(&mut reader), "short");
        Ok(())
    }

    #[test]
    fn reads_the_rest_and_then_the_file_that_takes_its_place() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("log");
        fs::write(&path, "first")?;
        let (mut reader, _) = follow(&path);
        assert_eq!(next(&mut reader), "first");

        let old = dir.path().join("log.1");
        fs::rename(&path, &old)?;
        File::options()
            .append(true)
            .open(&old)?
            .write_all(b"rest")?;
        fs::write(&path, "second")?;
        assert_eq!(next(&mut reader), "rest");
        assert_eq!(next(&mut reader), "second");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_a_file_without_a_size_once() {
        let (mut reader, signals) = follow(std::path::Path::new("/proc/version"));
        assert!(!next(&mut reader).is_empty());

        let interrupt = thread::spawn(move || {
            thread::sleep(INTERVAL * 2);
            signals.trigger();
        });
        let mut rest = Vec::new();
        assert!(reader.read_to_end(&mut rest).is_err());
        interrupt.join().expect("interrupt");
        let version = fs::read("/proc/version").expect("read");
        assert!(rest.len() < version.len(), "{rest:?}");
    }

    #[test]
    fn stops_when_interrupted() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("log");
        fs::write(&path, "")?;
        let (mut reader, signals) = follow(&path);

        let interrupt = thread::spawn(move || {
            thread::sleep(INTERVAL);
            signals.trigger();
        });
        assert!(reader.read(&mut [0; 64]).is_err());
        interrupt.join().expect("interrupt");
        Ok(())
    }
}
