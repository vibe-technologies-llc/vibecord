#[cfg(windows)]
use std::fs;
use std::{
    env,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::{Command, ExitCode, ExitStatus},
};

const PACKAGES: [&str; 2] = ["vibecord", "vibecord-shim"];
#[cfg(unix)]
const BINARY: &str = "vibecord";
#[cfg(windows)]
const SHIM: &str = "vibecord_shim.dll";
const TARGET_DIR_ENV: &str = "CARGO_TARGET_DIR";
#[cfg(windows)]
const USAGE: &str = "usage: cargo xtask install [--debug]

Install vibecord.exe in Cargo's bin directory (release unless --debug).
Start Phoenix with `vibecord run --temporary-trust`. Remove with `cargo uninstall vibecord`.";
#[cfg(unix)]
const USAGE: &str = "usage: cargo xtask <task>

tasks:
  install [--debug]   build vibecord and its preload shim (release unless --debug), then run
                      `vibecord install`, which copies both to the data directory and makes
                      Discord's menu entry, discord:// links and start-at-login go through vibecord";

#[derive(Debug, thiserror::Error)]
enum TaskError {
    #[error("no task given\n\n{USAGE}")]
    MissingTask,
    #[error("unknown task `{0}`\n\n{USAGE}")]
    UnknownTask(String),
    #[error("unknown option `{option}` for `{task}`\n\n{USAGE}")]
    UnknownOption { task: &'static str, option: String },
    #[error("starting {program} failed")]
    Spawn {
        program: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{step} failed ({status})")]
    StepFailed {
        step: &'static str,
        status: ExitStatus,
    },
    #[cfg(windows)]
    #[error("Cargo's installation directory could not be found")]
    NoCargoHome,
    #[cfg(windows)]
    #[error("copying the native injection DLL from {from} to {to} failed")]
    CopyShim {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    Release,
    Debug,
}

impl Profile {
    fn directory(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Debug => "debug",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Task {
    Help,
    Install(Profile),
}

fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Task, TaskError> {
    let task = arguments.next().ok_or(TaskError::MissingTask)?;

    match task.as_str() {
        "help" | "-h" | "--help" => Ok(Task::Help),

        "install" => {
            let mut profile = Profile::Release;

            for option in arguments {
                match option.as_str() {
                    "--debug" => profile = Profile::Debug,
                    "--release" => profile = Profile::Release,

                    _ => {
                        return Err(TaskError::UnknownOption {
                            task: "install",
                            option,
                        });
                    }
                }
            }

            Ok(Task::Install(profile))
        }

        _ => Err(TaskError::UnknownTask(task)),
    }
}

fn workspace_root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));

    manifest.parent().unwrap_or(manifest).to_owned()
}

fn target_directory(root: &Path, configured: Option<OsString>) -> PathBuf {
    configured
        .filter(|directory| !directory.is_empty())
        .map_or_else(|| root.join("target"), |directory| root.join(directory))
}

fn build_arguments(profile: Profile) -> Vec<&'static str> {
    let mut arguments = vec!["build", "--locked"];

    for package in PACKAGES {
        arguments.extend(["--package", package]);
    }

    if profile == Profile::Release {
        arguments.push("--release");
    }

    arguments
}

#[cfg(windows)]
fn install_arguments(profile: Profile) -> Vec<&'static str> {
    let mut arguments = vec![
        "install",
        "--locked",
        "--path",
        "crates/vibecord",
        "--bin",
        "vibecord",
    ];

    if profile == Profile::Debug {
        arguments.push("--debug");
    }

    arguments
}

#[cfg(windows)]
fn install(profile: Profile) -> Result<(), TaskError> {
    let root = workspace_root();
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());

    run(
        "building vibecord and its native injection DLL",
        Command::new(&cargo)
            .args(build_arguments(profile))
            .current_dir(&root),
    )?;

    run(
        "installing vibecord",
        Command::new(&cargo)
            .args(install_arguments(profile))
            .current_dir(&root),
    )?;

    let from = target_directory(&root, env::var_os(TARGET_DIR_ENV))
        .join(profile.directory())
        .join(SHIM);
    let install_root = env::var_os("CARGO_INSTALL_ROOT")
        .or_else(|| env::var_os("CARGO_HOME"))
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".cargo")))
        .ok_or(TaskError::NoCargoHome)?;
    let to = install_root.join("bin").join(SHIM);

    fs::create_dir_all(to.parent().unwrap_or(&install_root)).map_err(|source| {
        TaskError::CopyShim {
            from: from.clone(),
            to: to.clone(),
            source,
        }
    })?;
    fs::copy(&from, &to).map_err(|source| TaskError::CopyShim { from, to, source })?;

    eprintln!("Close Discord, then run `vibecord run --temporary-trust`.");
    Ok(())
}

fn run(step: &'static str, command: &mut Command) -> Result<(), TaskError> {
    let program = PathBuf::from(command.get_program());

    let status = command
        .status()
        .map_err(|source| TaskError::Spawn { program, source })?;

    if status.success() {
        Ok(())
    } else {
        Err(TaskError::StepFailed { step, status })
    }
}

#[cfg(unix)]
fn install(profile: Profile) -> Result<(), TaskError> {
    let root = workspace_root();
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());

    let binary = target_directory(&root, env::var_os(TARGET_DIR_ENV))
        .join(profile.directory())
        .join(BINARY);

    eprintln!(
        "building {} ({})",
        PACKAGES.join(" and "),
        profile.directory()
    );
    run(
        "building vibecord",
        Command::new(cargo)
            .args(build_arguments(profile))
            .current_dir(&root),
    )?;

    eprintln!("installing from {}", binary.display());
    run(
        "`vibecord install`",
        Command::new(&binary).arg("install").current_dir(&root),
    )
}

fn report(error: &dyn std::error::Error) {
    eprintln!("error: {error}");

    let mut source = error.source();

    while let Some(cause) = source {
        eprintln!("  caused by: {cause}");
        source = cause.source();
    }
}

fn main() -> ExitCode {
    let outcome = parse(env::args().skip(1)).and_then(|task| match task {
        Task::Help => {
            println!("{USAGE}");
            Ok(())
        }

        Task::Install(profile) => install(profile),
    });

    match outcome {
        Ok(()) => ExitCode::SUCCESS,

        Err(error) => {
            report(&error);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(arguments: &[&str]) -> Result<Task, TaskError> {
        parse(arguments.iter().map(|argument| argument.to_string()))
    }

    #[test]
    fn install_builds_release_unless_asked_for_debug() {
        assert_eq!(
            parsed(&["install"]).unwrap(),
            Task::Install(Profile::Release)
        );
        assert_eq!(
            parsed(&["install", "--debug"]).unwrap(),
            Task::Install(Profile::Debug)
        );
    }

    #[test]
    fn unknown_tasks_and_options_are_refused() {
        assert!(matches!(parsed(&[]), Err(TaskError::MissingTask)));
        assert!(matches!(
            parsed(&["deploy"]),
            Err(TaskError::UnknownTask(task)) if task == "deploy"
        ));
        assert!(matches!(
            parsed(&["install", "--fast"]),
            Err(TaskError::UnknownOption { option, .. }) if option == "--fast"
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_installs_the_cli_and_builds_the_native_dll() {
        let arguments = install_arguments(Profile::Release);

        assert_eq!(
            arguments,
            [
                "install",
                "--locked",
                "--path",
                "crates/vibecord",
                "--bin",
                "vibecord"
            ]
        );
        assert!(install_arguments(Profile::Debug).contains(&"--debug"));
        assert!(
            build_arguments(Profile::Release)
                .windows(2)
                .any(|pair| pair == ["--package", "vibecord-shim"])
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_build_covers_the_shim_so_it_never_goes_stale() {
        let arguments = build_arguments(Profile::Release);

        assert!(
            arguments
                .windows(2)
                .any(|pair| pair == ["--package", "vibecord-shim"])
        );
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair == ["--package", "vibecord"])
        );
        assert!(arguments.contains(&"--release"));
        assert!(!build_arguments(Profile::Debug).contains(&"--release"));
    }

    #[cfg(unix)]
    #[test]
    fn the_target_directory_follows_cargo_target_dir() {
        let root = Path::new("/work/vibecord");

        assert_eq!(target_directory(root, None), root.join("target"));
        assert_eq!(
            target_directory(root, Some("/cache/target".into())),
            PathBuf::from("/cache/target")
        );
        assert_eq!(target_directory(root, Some("out".into())), root.join("out"));
    }
}
