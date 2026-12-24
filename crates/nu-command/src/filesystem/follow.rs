use nu_protocol::{Signals, Span, shell_error::bridge::ShellErrorBridge};
use source::Source;
use std::{
    fs::File,
    io::{self, Read},
    path::PathBuf,
    thread,
    time::Duration,
};

/// How often to look for new data, and so how long an interrupt can go unnoticed.
const INTERVAL: Duration = Duration::from_millis(100);

/// Reads a file and then waits for more data, until interrupted.
///
/// Like `tail -F`, this keeps following the path: it starts over if the file is truncated, and goes
/// on with the new file if another one takes its place, as when logs are rotated. On Windows, what
/// was written right before that can be missed, see [`Source`].
pub struct FollowReader {
    source: Source,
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
            source: Source::new(file, path)?,
            position: 0,
            has_size: false,
            signals,
            span,
        })
    }

    fn read_more(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.source.read_at(self.position, buf)?;
        self.position += read as u64;
        if read > 0 && !self.has_size {
            self.has_size = self.source.size()? > 0;
        }
        Ok(read)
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

            if let Some(source) = self.source.replacement() {
                // Something can have been written between the last read and the replacement.
                let read = self.read_more(buf)?;
                if read > 0 {
                    return Ok(read);
                }
                self.source = source;
                self.position = 0;
                self.has_size = false;
            } else if self.has_size && self.source.size()? < self.position {
                self.position = 0;
            } else {
                thread::sleep(INTERVAL);
            }
        }
    }
}

#[cfg(not(windows))]
mod source {
    use same_file::Handle;
    use std::{
        fs::File,
        io::{self, Read, Seek, SeekFrom},
        path::PathBuf,
    };

    /// The file to follow. It stays open, also after another file has taken its place.
    pub struct Source {
        file: Handle,
        path: PathBuf,
    }

    impl Source {
        pub fn new(file: File, path: PathBuf) -> io::Result<Self> {
            let file = Handle::from_file(file)?;
            Ok(Self { file, path })
        }

        pub fn read_at(&mut self, position: u64, buf: &mut [u8]) -> io::Result<usize> {
            let file = self.file.as_file_mut();
            file.seek(SeekFrom::Start(position))?;
            file.read(buf)
        }

        pub fn size(&self) -> io::Result<u64> {
            Ok(self.file.as_file().metadata()?.len())
        }

        /// The file that has taken the place of this one, if any. While the path is missing, this
        /// is still the file to follow.
        pub fn replacement(&self) -> Option<Self> {
            let file = Handle::from_path(&self.path).ok()?;
            (file != self.file).then(|| Self {
                file,
                path: self.path.clone(),
            })
        }
    }
}

#[cfg(windows)]
mod source {
    use same_file::Handle;
    use std::{
        fs::{File, OpenOptions},
        io::{self, Read, Seek, SeekFrom},
        os::windows::fs::OpenOptionsExt,
        path::{Path, PathBuf},
    };

    /// Another program has the file open and doesn't share it.
    const ERROR_SHARING_VIOLATION: i32 = 32;

    /// The file to follow.
    ///
    /// Some programs, such as `Add-Content` in Windows PowerShell 5.1, can't write to a file while
    /// another program has it open for reading. So it's only open for reading while there is
    /// something to read, and `file` can only look at its attributes. Once another file has taken
    /// its place, the rest can't be read anymore.
    pub struct Source {
        file: Handle,
        reader: Option<File>,
        path: PathBuf,
    }

    impl Source {
        pub fn new(reader: File, path: PathBuf) -> io::Result<Self> {
            Ok(Self {
                file: open_attributes(&path)?,
                reader: Some(reader),
                path,
            })
        }

        pub fn read_at(&mut self, position: u64, buf: &mut [u8]) -> io::Result<usize> {
            if self.size()? <= position {
                // An empty file is still open here.
                self.reader = None;
                return Ok(0);
            }
            if self.reader.is_none() {
                self.reader = self.open_reader()?;
            }
            let Some(reader) = &mut self.reader else {
                return Ok(0);
            };
            reader.seek(SeekFrom::Start(position))?;
            let read = reader.read(buf)?;
            // Close it right after the last byte, since it can take long until the next call.
            if read == 0 || self.size()? <= position + read as u64 {
                self.reader = None;
            }
            Ok(read)
        }

        /// Gives `None` if the file can't be read right now, because another program has locked it
        /// or because the path leads to another file or nowhere.
        fn open_reader(&self) -> io::Result<Option<File>> {
            let reader = match File::open(&self.path) {
                Ok(reader) => reader,
                Err(err)
                    if err.kind() == io::ErrorKind::NotFound
                        || err.raw_os_error() == Some(ERROR_SHARING_VIOLATION) =>
                {
                    return Ok(None);
                }
                Err(err) => return Err(err),
            };
            let is_same = Handle::from_file(reader.try_clone()?)? == self.file;
            Ok(is_same.then_some(reader))
        }

        pub fn size(&self) -> io::Result<u64> {
            Ok(self.file.as_file().metadata()?.len())
        }

        /// The file that has taken the place of this one, if any. While the path is missing, this
        /// is still the file to follow.
        pub fn replacement(&self) -> Option<Self> {
            let file = open_attributes(&self.path).ok()?;
            (file != self.file).then(|| Self {
                file,
                reader: None,
                path: self.path.clone(),
            })
        }
    }

    /// Open a file without access to its content.
    fn open_attributes(path: &Path) -> io::Result<Handle> {
        Handle::from_file(OpenOptions::new().access_mode(0).open(path)?)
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
        #[cfg(not(windows))]
        assert_eq!(next(&mut reader), "rest");
        assert_eq!(next(&mut reader), "second");
        Ok(())
    }

    /// Some programs open a log without sharing it, which fails if it's open for reading.
    #[cfg(windows)]
    #[test]
    fn does_not_lock_out_other_programs() -> io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("log");
        fs::write(&path, "old")?;
        let (mut reader, _) = follow(&path);
        assert_eq!(next(&mut reader), "old");

        let writer = thread::spawn(move || -> io::Result<()> {
            let mut options = File::options();
            options.append(true).share_mode(0);
            let mut attempts = 0;
            let mut file = loop {
                match options.open(&path) {
                    Ok(file) => break file,
                    // The follower can be reading right now.
                    Err(err) if attempts == 50 => return Err(err),
                    Err(_) => attempts += 1,
                }
                thread::sleep(INTERVAL / 10);
            };
            file.write_all(b"new")?;
            // Keep the file locked for a while. The follower has to wait for that.
            thread::sleep(INTERVAL * 2);
            Ok(())
        });
        assert_eq!(next(&mut reader), "new");
        writer.join().expect("writer")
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
