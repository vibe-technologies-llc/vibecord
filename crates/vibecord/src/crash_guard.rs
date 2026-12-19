use std::{
    fs, io,
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::ExitStatus,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use vibecord_inject::FINGERPRINT_TAG;

pub const EARLY: Duration = Duration::from_secs(60);
const CRASHES_ALLOWED: u32 = 2;
const CRASH_SIGNALS: [i32; 6] = [
    libc::SIGSEGV,
    libc::SIGABRT,
    libc::SIGILL,
    libc::SIGBUS,
    libc::SIGFPE,
    libc::SIGTRAP,
];
const SIGNAL_EXIT_BASE: i32 = 128;

#[derive(Debug, Deserialize, Serialize)]
struct Record {
    build: String,
    engine: String,
    crashes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashGuard {
    path: PathBuf,
    build: String,
    crashes: u32,
}

impl CrashGuard {
    pub fn load(path: &Path, build: &str) -> Self {
        let crashes = fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<Record>(&text).ok())
            .filter(|record| record.build == build && record.engine == FINGERPRINT_TAG)
            .map_or(0, |record| record.crashes);

        Self {
            path: path.to_owned(),
            build: build.to_owned(),
            crashes,
        }
    }

    pub fn holds_hooks_back(&self) -> bool {
        self.crashes >= CRASHES_ALLOWED
    }

    pub fn crashes(&self) -> u32 {
        self.crashes
    }

    pub fn record(&mut self) -> io::Result<()> {
        self.crashes += 1;

        let record = Record {
            build: self.build.clone(),
            engine: FINGERPRINT_TAG.to_owned(),
            crashes: self.crashes,
        };
        let text = serde_json::to_string(&record).map_err(io::Error::other)?;

        fs::write(&self.path, text)
    }

    pub fn clear(&mut self) -> io::Result<()> {
        self.crashes = 0;

        match fs::remove_file(&self.path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

fn signal_of(status: ExitStatus) -> Option<i32> {
    status
        .signal()
        .or_else(|| status.code().map(|code| code - SIGNAL_EXIT_BASE))
}

pub fn crashed_early(status: ExitStatus, lived: Duration) -> bool {
    lived < EARLY && signal_of(status).is_some_and(|signal| CRASH_SIGNALS.contains(&signal))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("vibecord-crash-{name}-{}", std::process::id()));
            let _ = fs::remove_file(&path);

            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn hooks_are_held_back_after_two_crashes_of_the_same_build() {
        let scratch = Scratch::new("two");
        let mut guard = CrashGuard::load(&scratch.0, "2.0.101989");

        guard.record().unwrap();

        let after_one = CrashGuard::load(&scratch.0, "2.0.101989");

        guard.record().unwrap();

        let after_two = CrashGuard::load(&scratch.0, "2.0.101989");
        let next_build = CrashGuard::load(&scratch.0, "2.0.102020");

        assert!(!after_one.holds_hooks_back());
        assert!(after_two.holds_hooks_back());
        assert_eq!(next_build.crashes(), 0);
    }

    #[test]
    fn a_cleared_guard_starts_over() {
        let scratch = Scratch::new("clear");
        let mut guard = CrashGuard::load(&scratch.0, "2.0.101989");

        guard.record().unwrap();
        guard.clear().unwrap();
        guard.clear().unwrap();

        assert_eq!(CrashGuard::load(&scratch.0, "2.0.101989").crashes(), 0);
    }

    #[test]
    fn another_engine_s_crashes_do_not_count() {
        let scratch = Scratch::new("engine");

        fs::write(
            &scratch.0,
            r#"{"build":"2.0.101989","engine":"an older one","crashes":5}"#,
        )
        .unwrap();

        assert_eq!(CrashGuard::load(&scratch.0, "2.0.101989").crashes(), 0);
    }

    #[test]
    fn only_a_crash_signal_soon_after_the_start_is_an_early_crash() {
        let killed_by = |signal: i32| ExitStatus::from_raw(signal);
        let exited_with = |code: i32| ExitStatus::from_raw(code << 8);
        let soon = Duration::from_secs(5);

        assert!(crashed_early(killed_by(libc::SIGSEGV), soon));
        assert!(crashed_early(exited_with(128 + libc::SIGABRT), soon));
        assert!(!crashed_early(killed_by(libc::SIGTERM), soon));
        assert!(!crashed_early(exited_with(0), soon));
        assert!(!crashed_early(exited_with(1), soon));
        assert!(!crashed_early(killed_by(libc::SIGSEGV), EARLY));
    }
}
