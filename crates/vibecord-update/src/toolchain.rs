use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
};

use http::Method;
use tokio::process::Command;
use vibecord_sync::{HttpsClient, Outgoing, sha256};

use crate::{
    Progress, Report, UpdateError,
    workspace::{Workspace, file_error},
};

const OLDEST_CARGO_FILE: &str = "crates/vibecord-update/oldest-cargo.txt";
const RUSTUP_DIST: &str = "https://static.rust-lang.org/rustup/dist";
const RUSTUP_LIMIT: u64 = 128 * 1024 * 1024;

type Version = (u32, u32, u32);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Reported {
    version: Version,
    host: String,
}

#[derive(Clone, Debug)]
pub struct Toolchain {
    cargo: PathBuf,
    pub host: String,
    environment: Vec<(&'static str, PathBuf)>,
}

impl Toolchain {
    pub fn cargo(&self) -> &Path {
        &self.cargo
    }

    pub fn environment(&self) -> &[(&'static str, PathBuf)] {
        &self.environment
    }
}

fn parse_version(text: &str) -> Option<Version> {
    let mut parts = text
        .trim()
        .split(['.', '-'])
        .map(|part| part.parse::<u32>().ok());

    Some((parts.next()??, parts.next()??, parts.next()??))
}

fn parse_report(text: &str) -> Option<Reported> {
    let field = |name: &str| text.lines().find_map(|line| line.strip_prefix(name));

    Some(Reported {
        version: parse_version(field("release: ")?)?,
        host: field("host: ")?.trim().to_owned(),
    })
}

async fn ask(cargo: &Path, environment: &[(&'static str, PathBuf)]) -> Option<Reported> {
    let output = Command::new(cargo)
        .arg("-vV")
        .envs(environment.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;

    parse_report(&String::from_utf8_lossy(&output.stdout))
}

fn oldest_cargo(source: &Path) -> Result<Version, UpdateError> {
    let path = source.join(OLDEST_CARGO_FILE);

    match fs::read_to_string(&path) {
        Ok(text) => parse_version(&text).ok_or(UpdateError::UnexpectedSource),

        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            parse_version(include_str!("../oldest-cargo.txt")).ok_or(UpdateError::UnexpectedSource)
        }

        Err(error) => Err(file_error(&path)(error)),
    }
}

fn installed_cargos() -> impl Iterator<Item = PathBuf> {
    let program = format!("cargo{}", env::consts::EXE_SUFFIX);
    let home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".cargo")));

    [
        Some(PathBuf::from(&program)),
        home.map(|home| home.join("bin").join(program)),
    ]
    .into_iter()
    .flatten()
}

fn rustup_platform() -> Option<&'static str> {
    match (env::consts::ARCH, env::consts::OS) {
        ("x86_64", "linux") => Some("x86_64-unknown-linux-gnu"),
        ("x86_64", "windows") => Some("x86_64-pc-windows-msvc"),
        _ => None,
    }
}

async fn fetch_rustup(
    https: &HttpsClient,
    directory: &Path,
    report: Report<'_>,
) -> Result<PathBuf, UpdateError> {
    let platform = rustup_platform().ok_or(UpdateError::UnsupportedPlatform)?;
    let name = format!("rustup-init{}", env::consts::EXE_SUFFIX);
    let url = format!("{RUSTUP_DIST}/{platform}/{name}");
    let path = directory.join(&name);
    let failed = |source| UpdateError::Download {
        what: "the Rust installer",
        source,
    };

    fs::create_dir_all(directory).map_err(file_error(directory))?;

    let published = https
        .send(Outgoing::new(Method::GET, format!("{url}.sha256")))
        .await
        .map_err(failed)?;

    https
        .download(
            Outgoing::new(Method::GET, url),
            &path,
            RUSTUP_LIMIT,
            &|received, total| report(Progress::Downloading { received, total }),
        )
        .await
        .map_err(failed)?;

    let downloaded = fs::read(&path).map_err(file_error(&path))?;
    let digest: String = sha256(&downloaded)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    if !published.is_success() || !published.body.starts_with(digest.as_bytes()) {
        return Err(UpdateError::ChecksumMismatch);
    }

    make_executable(&path)?;
    Ok(path)
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), UpdateError> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(file_error(path))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), UpdateError> {
    Ok(())
}

async fn run_rustup(
    program: &Path,
    arguments: &[&str],
    environment: &[(&'static str, PathBuf)],
) -> Result<(), UpdateError> {
    let status = Command::new(program)
        .args(arguments)
        .envs(environment.iter().map(|(name, value)| (name, value)))
        .env_remove("RUSTUP_TOOLCHAIN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|source| UpdateError::Start {
            program: program.to_owned(),
            source,
        })?;

    status
        .success()
        .then_some(())
        .ok_or(UpdateError::RustInstall { status })
}

async fn own_toolchain(
    https: &HttpsClient,
    workspace: &Workspace,
    oldest: Version,
    report: Report<'_>,
) -> Result<Toolchain, UpdateError> {
    let directory = workspace.toolchain();
    let programs = directory.join("cargo").join("bin");
    let cargo = programs.join(format!("cargo{}", env::consts::EXE_SUFFIX));
    let rustup = programs.join(format!("rustup{}", env::consts::EXE_SUFFIX));
    let homes = [
        ("CARGO_HOME", directory.join("cargo")),
        ("RUSTUP_HOME", directory.join("rustup")),
    ];
    let mut environment = homes.to_vec();

    environment.push(("RUSTUP_TOOLCHAIN", PathBuf::from("stable")));

    let mut found = ask(&cargo, &environment).await;

    if found.as_ref().is_none_or(|found| found.version < oldest) {
        if rustup.is_file() {
            report(Progress::InstallingRust);
            run_rustup(
                &rustup,
                &["toolchain", "install", "stable", "--profile", "minimal"],
                &homes,
            )
            .await?;
        } else {
            let installer = fetch_rustup(https, &directory, report).await?;

            report(Progress::InstallingRust);
            run_rustup(
                &installer,
                &[
                    "-y",
                    "--no-modify-path",
                    "--profile",
                    "minimal",
                    "--default-toolchain",
                    "stable",
                ],
                &homes,
            )
            .await?;
        }

        found = ask(&cargo, &environment).await;
    }

    let found = found.ok_or_else(|| UpdateError::UnknownCargo {
        program: cargo.clone(),
    })?;

    Ok(Toolchain {
        cargo,
        host: found.host,
        environment,
    })
}

pub async fn choose(
    https: &HttpsClient,
    workspace: &Workspace,
    report: Report<'_>,
) -> Result<Toolchain, UpdateError> {
    let oldest = oldest_cargo(&workspace.source())?;

    check_linker().await?;

    for cargo in installed_cargos() {
        if let Some(found) = ask(&cargo, &[]).await
            && found.version >= oldest
        {
            return Ok(Toolchain {
                cargo,
                host: found.host,
                environment: Vec::new(),
            });
        }
    }

    own_toolchain(https, workspace, oldest, report).await
}

#[cfg(unix)]
async fn check_linker() -> Result<(), UpdateError> {
    let found = env::var_os("PATH")
        .is_some_and(|path| env::split_paths(&path).any(|folder| folder.join("cc").is_file()));

    found.then_some(()).ok_or(UpdateError::LinkerMissing)
}

#[cfg(windows)]
async fn check_linker() -> Result<(), UpdateError> {
    let on_path = env::var_os("PATH")
        .is_some_and(|path| env::split_paths(&path).any(|folder| folder.join("cl.exe").is_file()));

    if on_path {
        return Ok(());
    }

    let finder = env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .ok_or(UpdateError::BuildToolsMissing)?
        .join(r"Microsoft Visual Studio\Installer\vswhere.exe");
    let output = Command::new(finder)
        .args([
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ])
        .output()
        .await
        .map_err(|_| UpdateError::BuildToolsMissing)?;

    (!output.stdout.trim_ascii().is_empty())
        .then_some(())
        .ok_or(UpdateError::BuildToolsMissing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number_and_ignore_the_channel() {
        assert_eq!(parse_version("1.101.0\n"), Some((1, 101, 0)));
        assert_eq!(parse_version("1.102.0-nightly"), Some((1, 102, 0)));
        assert!(parse_version("1.99.2") < parse_version("1.101.0"));
        assert_eq!(parse_version("cargo"), None);
    }

    #[test]
    fn cargo_reports_its_release_and_host() {
        let report = "cargo 1.101.0 (abc 2026-12-01)\nrelease: 1.101.0\nhost: x86_64-unknown-linux-gnu\nos: Arch\n";

        assert_eq!(
            parse_report(report),
            Some(Reported {
                version: (1, 101, 0),
                host: "x86_64-unknown-linux-gnu".to_owned(),
            })
        );
        assert_eq!(parse_report("command not found"), None);
    }
}
