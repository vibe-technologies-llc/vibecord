mod autostart;
mod config;
mod doctor;
mod effects;
mod handoff;
mod install;
mod launch;
mod paths;
mod phoenix;
mod settings_file;
mod trust;

use std::{error::Error, process::ExitCode};

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;
use vibecord_plugin_api::SettingKind;
use vibecord_surface::Surface;

use crate::{config::Config, doctor::Verdict, paths::Paths};

const LOG_ENV: &str = "VIBECORD_LOG";

#[derive(Parser)]
#[command(
    name = "vibecord",
    version,
    about = "Client mod host for Discord Phoenix, the native Rust Discord client"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Launch Phoenix with plugins active (the default)")]
    Run {
        #[arg(last = true, help = "Arguments passed through to Phoenix")]
        args: Vec<String>,
    },
    #[command(about = "List built-in plugins, whether they are enabled, and their settings")]
    Plugins,
    #[command(
        about = "Check whether the installed Phoenix build still fits vibecord's assumptions"
    )]
    Doctor,
    #[command(about = "Show where vibecord keeps its config, authority and trust bundle")]
    Paths,
    #[command(about = "Show the in-client hooks and whether each one installed at the last launch")]
    Hooks,
    #[command(
        about = "Copy vibecord to a stable place and make the Discord menu entry and discord:// links start Discord through it"
    )]
    Install,
    #[command(about = "Remove what `vibecord install` put in place")]
    Uninstall,
}

fn report(error: &dyn Error) -> ExitCode {
    eprintln!("error: {error}");

    let mut source = error.source();

    while let Some(cause) = source {
        eprintln!("  caused by: {cause}");
        source = cause.source();
    }

    ExitCode::FAILURE
}

fn describe_kind(kind: &SettingKind) -> String {
    match kind {
        SettingKind::Bool { default } => format!("bool, default {default}"),
        SettingKind::Integer { default, min, max } => {
            format!("integer {min}..={max}, default {default}")
        }
        SettingKind::Text { default } => format!("text, default {default:?}"),
        SettingKind::Choice { default, options } => {
            format!("one of {options:?}, default {default:?}")
        }
    }
}

fn list_plugins(paths: &Paths) -> Result<(), config::ConfigError> {
    let config = Config::load(&paths.config_file)?;

    let surface = Surface::from_overrides(&config.surface).unwrap_or_default();

    for plugin in vibecord_plugins::builtin(&surface) {
        let meta = plugin.meta();
        let state = if config.is_enabled(plugin.as_ref())? {
            "on "
        } else {
            "off"
        };

        println!("[{state}] {} ({})", meta.name, meta.id);
        println!("      {}", meta.description);

        for setting in meta.settings {
            println!(
                "      {} = {}: {}",
                setting.key,
                describe_kind(&setting.kind),
                setting.description
            );
        }

        for command in meta.message_commands {
            println!("      Apps ▸ {}: {}", command.name, command.description);
        }

        for command in meta.chat_commands {
            println!("      /{}: {}", command.name, command.description);
        }
    }

    println!(
        "\nToggle and configure plugins with /vibecord inside Discord, or in {}, e.g. [plugins.fake-nitro] enabled = true",
        paths.config_file.display()
    );

    Ok(())
}

fn print_doctor(paths: &Paths) -> ExitCode {
    let findings = doctor::diagnose(paths);

    for finding in &findings {
        let tag = match finding.verdict {
            Verdict::Pass => "ok  ",
            Verdict::Warn => "warn",
            Verdict::Fail => "FAIL",
        };

        println!("[{tag}] {:<13} {}", finding.probe, finding.detail);
    }

    if findings
        .iter()
        .any(|finding| finding.verdict == Verdict::Fail)
    {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env(LOG_ENV).unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let paths = match Paths::discover() {
        Ok(paths) => paths,
        Err(error) => return report(&error),
    };

    match Cli::parse()
        .command
        .unwrap_or(Command::Run { args: Vec::new() })
    {
        Command::Run { args } => match launch::run(&paths, &args).await {
            Ok(status) => status
                .code()
                .and_then(|code| u8::try_from(code).ok())
                .map_or(ExitCode::FAILURE, ExitCode::from),
            Err(error) => report(&error),
        },
        Command::Plugins => {
            list_plugins(&paths).map_or_else(|error| report(&error), |()| ExitCode::SUCCESS)
        }
        Command::Doctor => print_doctor(&paths),
        Command::Paths => {
            println!("config        {}", paths.config_file.display());
            println!("data          {}", paths.data_directory.display());
            println!("authority     {}", paths.authority_certificate.display());
            println!("trust bundle  {}", paths.trust_bundle.display());
            println!("shim          {}", paths.shim.display());
            println!("hook status   {}", paths.inject_status.display());
            println!("hook cache    {}", paths.inject_cache.display());
            println!("control       {}", paths.control_socket.display());
            println!("installed     {}", paths.install_directory.display());
            println!("menu entry    {}", paths.desktop_entry.display());
            println!("autostart     {}", paths.autostart_entry.display());
            ExitCode::SUCCESS
        }
        Command::Hooks => print_hooks(&paths),
        Command::Install => match install::install(&paths) {
            Ok(installed) => {
                println!("installed     {}", installed.binary.display());
                println!("              {}", installed.shim.display());
                println!("menu entry    {}", installed.entry.display());
                if let Some(autostart) = &installed.autostart {
                    println!("autostart     {}", autostart.display());
                }
                println!(
                    "\nDiscord's menu entry, discord:// links and Discord's own start-at-login entry now start Discord through vibecord. Run `vibecord install` again after rebuilding to update the installed copy."
                );
                ExitCode::SUCCESS
            }
            Err(error) => report(&error),
        },
        Command::Uninstall => match install::uninstall(&paths) {
            Ok(uninstalled) if uninstalled.is_empty() => {
                println!("Nothing to remove; vibecord is not installed.");
                ExitCode::SUCCESS
            }
            Ok(uninstalled) => {
                for path in uninstalled.removed {
                    println!("removed       {}", path.display());
                }
                if let Some(path) = uninstalled.restored {
                    println!("restored      {}", path.display());
                }
                ExitCode::SUCCESS
            }
            Err(error) => report(&error),
        },
    }
}

fn print_hooks(paths: &Paths) -> ExitCode {
    let config = match Config::load(&paths.config_file) {
        Ok(config) => config,
        Err(error) => return report(&error),
    };

    if !config.inject.enabled {
        println!(
            "In-client injection is off. Enable it with `[inject] enabled = true` in {}.",
            paths.config_file.display()
        );
        return ExitCode::SUCCESS;
    }

    match vibecord_inject::InjectReport::load(&paths.inject_status) {
        Err(_) => {
            println!("No hook status yet. Launch Phoenix once with `vibecord run`.");
            ExitCode::SUCCESS
        }
        Ok(report) => {
            println!(
                "{} of {} hooks installed in {}\n",
                report.installed(),
                report.hooks.len(),
                report.image
            );

            for hook in &report.hooks {
                let tag = if hook.state.is_installed() {
                    "on "
                } else {
                    "off"
                };

                println!("[{tag}] {:<18} {}", hook.id, hook.summary);
                println!("      {}", hook.detail);
            }

            ExitCode::SUCCESS
        }
    }
}
