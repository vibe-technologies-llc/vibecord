use std::{
    fmt,
    fs::{self, File},
    io::{self, Write},
    mem,
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::Mutex;
use tracing::{Subscriber, warn};
use tracing_subscriber::{
    Layer,
    field::RecordFields,
    fmt::{
        FormatFields, MakeWriter,
        format::{DefaultFields, Writer},
    },
    registry::LookupSpan,
};

use crate::{launch::report_chain, paths::Paths};

const LIMIT: usize = 4 * 1024 * 1024;
const FULL_NOTICE: &str = "this log is full; nothing more of this launch is written to it\n";

#[derive(Debug, thiserror::Error)]
pub enum LogError {
    #[error("creating the folder {path} for the log failed")]
    Directory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[cfg(unix)]
    #[error("another vibecord is writing to the log {path}")]
    InUse { path: PathBuf },
    #[error("keeping the last log as {path} failed")]
    Keep {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("creating the log {path} failed")]
    Create {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

struct Capped {
    file: File,
    path: PathBuf,
    written: usize,
    full: bool,
}

impl Capped {
    fn write(&mut self, bytes: &[u8]) {
        if self.full {
            return;
        }

        let fits = self.written + bytes.len() <= LIMIT - FULL_NOTICE.len();
        let next = if fits { bytes } else { FULL_NOTICE.as_bytes() };

        self.full = !fits;
        self.written += next.len();

        let _ = self.file.write_all(next);
    }
}

enum Sink {
    Waiting(Vec<u8>),
    Open(Capped),
    Closed,
}

impl Default for Sink {
    fn default() -> Self {
        Self::Waiting(Vec::new())
    }
}

#[derive(Clone, Default)]
pub struct LogFile(Arc<Mutex<Sink>>);

pub struct LogWriter(LogFile);

impl Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.append(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogFile {
    type Writer = LogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LogWriter(self.clone())
    }
}

#[derive(Default)]
struct UnstyledFields(DefaultFields);

impl<'writer> FormatFields<'writer> for UnstyledFields {
    fn format_fields<R: RecordFields>(&self, writer: Writer<'writer>, fields: R) -> fmt::Result {
        self.0.format_fields(writer, fields)
    }
}

#[cfg(unix)]
fn refuse_while_written(path: &Path) -> Result<(), LogError> {
    match File::open(path).map(|file| file.try_lock()) {
        Ok(Err(fs::TryLockError::WouldBlock)) => Err(LogError::InUse {
            path: path.to_owned(),
        }),
        _ => Ok(()),
    }
}

fn create(path: &Path, previous: &Path) -> Result<File, LogError> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory).map_err(|source| LogError::Directory {
            path: directory.to_owned(),
            source,
        })?;
    }

    #[cfg(unix)]
    refuse_while_written(path)?;

    match fs::rename(path, previous) {
        Err(source) if source.kind() != io::ErrorKind::NotFound => {
            return Err(LogError::Keep {
                path: previous.to_owned(),
                source,
            });
        }

        _ => {}
    }

    let mut options = File::options();

    options.write(true).create(true).truncate(true);

    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);

    let file = options.open(path).map_err(|source| LogError::Create {
        path: path.to_owned(),
        source,
    })?;

    #[cfg(unix)]
    let _ = file.try_lock();

    Ok(file)
}

impl LogFile {
    pub fn layer<S>(&self) -> impl Layer<S> + use<S>
    where
        S: Subscriber + for<'span> LookupSpan<'span>,
    {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .fmt_fields(UnstyledFields::default())
            .with_writer(self.clone())
    }

    fn append(&self, bytes: &[u8]) {
        match &mut *self.0.lock() {
            Sink::Waiting(held) if held.len() + bytes.len() <= LIMIT => {
                held.extend_from_slice(bytes);
            }

            Sink::Open(log) => log.write(bytes),
            Sink::Waiting(_) | Sink::Closed => {}
        }
    }

    pub fn record(&self, text: &str) {
        self.append(text.as_bytes());
    }

    pub fn path(&self) -> Option<PathBuf> {
        match &*self.0.lock() {
            Sink::Open(log) => Some(log.path.clone()),
            Sink::Waiting(_) | Sink::Closed => None,
        }
    }

    pub fn open(&self, path: &Path, previous: &Path) -> Result<(), LogError> {
        let mut sink = self.0.lock();

        let held = match &mut *sink {
            Sink::Waiting(held) => mem::take(held),
            Sink::Open(_) | Sink::Closed => return Ok(()),
        };

        match create(path, previous) {
            Ok(file) => {
                let mut log = Capped {
                    file,
                    path: path.to_owned(),
                    written: 0,
                    full: false,
                };

                log.write(&held);
                *sink = Sink::Open(log);
                Ok(())
            }

            Err(error) => {
                *sink = Sink::Closed;
                Err(error)
            }
        }
    }
}

pub fn open_for_launch(log: &LogFile, paths: &Paths) {
    if let Err(error) = log.open(&paths.log_file, &paths.previous_log_file) {
        warn!(error = %report_chain(&error), "this launch is not written to a log file");
    }
}

#[cfg(test)]
mod tests {
    use std::env;

    use tracing::{info, info_span};
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;

    struct Scratch {
        directory: PathBuf,
        log: PathBuf,
        previous: PathBuf,
    }

    fn scratch(name: &str) -> Scratch {
        let directory = env::temp_dir().join(format!("vibecord-log-{name}-{}", std::process::id()));

        Scratch {
            log: directory.join("vibecord.log"),
            previous: directory.join("vibecord.previous.log"),
            directory,
        }
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn what_was_logged_before_opening_is_written_and_the_last_log_is_kept() {
        let at = scratch("kept");

        for (launch, text) in ["first", "second"].into_iter().enumerate() {
            let log = LogFile::default();

            log.record(&format!("{text} before\n"));

            assert_eq!(log.path(), None);
            assert_eq!(at.log.exists(), launch > 0);

            log.open(&at.log, &at.previous).unwrap();
            log.open(&at.log, &at.previous).unwrap();
            log.record(&format!("{text} after\n"));

            assert_eq!(log.path(), Some(at.log.clone()));
        }

        assert_eq!(read(&at.log), "second before\nsecond after\n");
        assert_eq!(read(&at.previous), "first before\nfirst after\n");

        fs::remove_dir_all(at.directory).unwrap();
    }

    #[test]
    fn a_full_log_says_so_once_and_takes_nothing_more() {
        let at = scratch("full");
        let log = LogFile::default();
        let line = vec![b'x'; LIMIT / 3];

        log.open(&at.log, &at.previous).unwrap();

        for _ in 0..5 {
            log.append(&line);
        }

        log.record("late\n");

        let written = read(&at.log);

        assert!(written.len() <= LIMIT);
        assert!(written.ends_with(FULL_NOTICE));
        assert_eq!(written.matches(FULL_NOTICE).count(), 1);

        fs::remove_dir_all(at.directory).unwrap();
    }

    #[test]
    fn the_file_has_the_events_without_colour_codes() {
        let at = scratch("plain");
        let log = LogFile::default();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().with_writer(io::sink))
            .with(log.layer());

        log.open(&at.log, &at.previous).unwrap();

        tracing::subscriber::with_default(subscriber, || {
            let _span = info_span!("launch", port = 1234).entered();

            info!(plugins = 3, "started");
        });

        let written = read(&at.log);

        assert!(written.contains("started"));
        assert!(written.contains("port=1234"));
        assert!(written.contains("plugins=3"));
        assert!(!written.contains('\x1b'));

        fs::remove_dir_all(at.directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_log_is_private_and_a_running_one_is_not_moved() {
        use std::os::unix::fs::PermissionsExt;

        let at = scratch("running");
        let running = LogFile::default();
        let second = LogFile::default();

        running.open(&at.log, &at.previous).unwrap();
        running.record("running\n");

        let refused = second.open(&at.log, &at.previous);
        let mode = fs::metadata(&at.log).unwrap().permissions().mode();

        assert!(matches!(refused, Err(LogError::InUse { .. })));
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(read(&at.log), "running\n");
        assert!(!at.previous.exists());
        assert_eq!(second.path(), None);

        fs::remove_dir_all(at.directory).unwrap();
    }

    #[test]
    fn a_log_that_cannot_be_created_leaves_the_launch_alone() {
        let at = scratch("blocked");
        let log = LogFile::default();

        fs::create_dir_all(&at.directory).unwrap();
        fs::write(at.directory.join("taken"), "").unwrap();

        let refused = log.open(&at.directory.join("taken/vibecord.log"), &at.previous);

        log.record("still fine\n");

        assert!(matches!(refused, Err(LogError::Directory { .. })));
        assert_eq!(log.path(), None);

        fs::remove_dir_all(at.directory).unwrap();
    }
}
