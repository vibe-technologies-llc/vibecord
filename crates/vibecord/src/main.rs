#[cfg(unix)]
mod autostart;
mod config;
#[cfg(unix)]
mod crash_guard;
mod doctor;
mod effects;
#[cfg(unix)]
mod handoff;
#[cfg_attr(windows, path = "windows/install.rs")]
mod install;
mod launch;
mod log_file;
#[cfg_attr(windows, path = "windows/paths.rs")]
mod paths;
mod phoenix;
mod plugins;
#[cfg(unix)]
mod restart;
mod settings_file;
mod sync;
#[cfg(unix)]
mod trust;
mod update;

#[cfg(unix)]
use std::path::PathBuf;
use std::{error::Error, process::ExitCode};

use clap::{Parser, Subcommand};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};
#[cfg(unix)]
use vibecord_inject::InjectReport;
use vibecord_surface::Surface;

use crate::{config::Config, doctor::Verdict, log_file::LogFile, paths::Paths};
#[cfg(unix)]
use crate::{crash_guard::CrashGuard, launch::LaunchError, phoenix::LocateError};

const LOG_ENV: &str = "VIBECORD_LOG";
const SECONDS_PER_DAY: u64 = 24 * 60 * 60;

#[derive(Parser)]
#[command(
    name = "vibecord",
    version = update::version(),
    about = "Client mod host for Discord Phoenix, the native Rust Discord client"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    #[cfg_attr(
        unix,
        command(about = "Launch Phoenix with plugins active (the default)")
    )]
    #[cfg_attr(
        windows,
        command(
            about = "Launch Phoenix with plugins and the Vibecord panel (requires --temporary-trust)"
        )
    )]
    Run {
        #[cfg(windows)]
        #[arg(
            long,
            help = "Temporarily trust a new CA for the current Windows user, including other apps, until Phoenix exits"
        )]
        temporary_trust: bool,
        #[arg(last = true, help = "Arguments passed through to Phoenix")]
        args: Vec<String>,
    },
    #[command(
        about = "List built-in plugins with the settings in use, and change them",
        args_conflicts_with_subcommands = true
    )]
    Plugins {
        #[command(subcommand)]
        action: Option<plugins::Action>,
        #[arg(value_name = "ID", help = "Show only these plugins")]
        ids: Vec<String>,
        #[arg(long, help = "Show only the plugins that are on")]
        enabled: bool,
    },
    #[command(
        about = "Check whether the installed Phoenix build still fits vibecord's assumptions"
    )]
    Doctor,
    #[command(about = "Show where vibecord keeps its configuration and data")]
    Paths,
    #[cfg(unix)]
    #[command(about = "Show the in-client hooks and whether each one installed at the last launch")]
    Hooks {
        #[arg(
            long,
            value_name = "CLIENT",
            num_args = 0..=1,
            help = "Try every hook on a client binary on disk, the installed one by default, without starting Discord"
        )]
        check: Option<Option<PathBuf>>,
        #[arg(
            long,
            conflicts_with = "check",
            help = "Use the hooks again at the next launch after they were held back for crashing Discord"
        )]
        retry: bool,
    },
    #[cfg_attr(
        windows,
        command(about = "Copy vibecord to a stable place, where it can keep itself up to date")
    )]
    #[cfg_attr(
        unix,
        command(
            about = "Copy vibecord to a stable place and make the Discord menu entry and discord:// links start Discord through it"
        )
    )]
    Install,
    #[command(about = "Remove what `vibecord install` put in place")]
    Uninstall,
    #[command(
        about = "Build the newest version for this machine and install it, once Discord is closed"
    )]
    Update {
        #[arg(long, help = "Only say whether there is a newer version")]
        check: bool,
        #[arg(
            long,
            conflicts_with = "check",
            help = "Build and install the version this one replaced, and leave the current one out of automatic updates"
        )]
        back: bool,
    },
    #[command(
        subcommand,
        about = "Keep plugin settings in step across machines through your own vibecord-server, encrypted end to end"
    )]
    Sync(SyncCommand),
}

#[derive(Subcommand)]
enum DevicesCommand {
    #[command(about = "Sign another device out, so that it can no longer sync")]
    Revoke {
        #[arg(help = "The device's id, as `vibecord sync devices` lists it")]
        id: String,
    },
}

#[derive(Subcommand)]
enum SyncCommand {
    #[command(
        about = "Sign in to a vibecord-server with your Discord account and sync for the first time"
    )]
    Login {
        #[arg(help = "The server's address, such as https://sync.example.org")]
        server: String,
    },
    #[command(about = "Show the server, account and whether local changes wait to be sent")]
    Status,
    #[command(about = "Sync now: bring in other machines' changes and send this one's")]
    Now,
    #[command(about = "Keep one plugin's settings and saved data on this machine only")]
    Exclude {
        #[arg(help = "The plugin's id, as `vibecord plugins` lists it")]
        plugin: String,
    },
    #[command(about = "Share a plugin left out with `exclude` again")]
    Include {
        #[arg(help = "The plugin's id, as `vibecord plugins` lists it")]
        plugin: String,
    },
    #[command(about = "List the devices signed in to this account, or sign one of them out")]
    Devices {
        #[command(subcommand)]
        action: Option<DevicesCommand>,
    },
    #[command(about = "Change the sync passphrase, or enter the one another device changed it to")]
    Passphrase {
        #[arg(
            long,
            help = "Enter the new passphrase after it was changed on another device"
        )]
        enter: bool,
    },
    #[command(about = "Sign this machine out of settings sync")]
    Logout {
        #[arg(
            long,
            help = "Also delete the stored settings and every device's sign-in on the server"
        )]
        forget: bool,
    },
}

fn describe_error(error: &dyn Error) -> String {
    let mut text = format!("error: {error}\n");
    let mut source = error.source();

    while let Some(cause) = source {
        text.push_str(&format!("  caused by: {cause}\n"));
        source = cause.source();
    }

    text
}

fn report(error: &dyn Error) -> ExitCode {
    eprint!("{}", describe_error(error));
    ExitCode::FAILURE
}

fn report_stopped_launch(paths: &Paths, log: &LogFile, error: &dyn Error) -> ExitCode {
    if !launch::is_running(paths) {
        log_file::open_for_launch(log, paths);
    }

    let failed = report(error);

    log.record(&describe_error(error));

    if let Some(path) = log.path() {
        eprintln!("the log of this launch is {}", path.display());
    }

    failed
}

fn run_plugins(
    paths: &Paths,
    action: Option<&plugins::Action>,
    selection: &plugins::Selection,
) -> ExitCode {
    let output = match action {
        Some(action) => plugins::Target::of(paths).change(action),
        None => plugins::list(&paths.config_file, selection),
    };

    match output {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }

        Err(error) => report(&error),
    }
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

impl Command {
    fn default_log_level(&self) -> &'static str {
        match self {
            #[cfg(unix)]
            Self::Hooks { .. } => "error",
            Self::Doctor => "error",
            _ => "info",
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let command = Cli::parse().command.unwrap_or(Command::Run {
        #[cfg(windows)]
        temporary_trust: false,
        args: Vec::new(),
    });

    let log = LogFile::default();

    tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_env(LOG_ENV)
                .unwrap_or_else(|_| EnvFilter::new(command.default_log_level())),
        )
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(matches!(command, Command::Run { .. }).then(|| log.layer()))
        .init();

    let paths = match Paths::discover() {
        Ok(paths) => paths,
        Err(error) => return report(&error),
    };

    match command {
        #[cfg(windows)]
        Command::Run {
            temporary_trust: false,
            ..
        } => {
            eprintln!(
                "Windows needs your consent for each launch. Run `vibecord run --temporary-trust` to trust a temporary CA for your Windows user, including other apps, until Phoenix exits."
            );
            ExitCode::FAILURE
        }

        Command::Run { args, .. } => match launch::run(&paths, &args, &log).await {
            Ok(status) => status
                .code()
                .and_then(|code| u8::try_from(code).ok())
                .map_or(ExitCode::FAILURE, ExitCode::from),
            Err(error) => report_stopped_launch(&paths, &log, &error),
        },

        Command::Plugins {
            action,
            ids,
            enabled,
        } => run_plugins(
            &paths,
            action.as_ref(),
            &plugins::Selection {
                ids,
                only_enabled: enabled,
            },
        ),

        Command::Doctor => print_doctor(&paths),

        Command::Paths => {
            println!("config        {}", paths.config_file.display());
            println!("data          {}", paths.data_directory.display());
            println!("installed     {}", paths.install_directory.display());
            println!("log           {}", paths.log_file.display());
            println!("previous log  {}", paths.previous_log_file.display());

            #[cfg(unix)]
            {
                println!("authority     {}", paths.authority_certificate.display());
                println!("trust bundle  {}", paths.trust_bundle.display());
                println!("shim          {}", paths.shim.display());
                println!("hook status   {}", paths.inject_status.display());
                println!("hook cache    {}", paths.inject_cache.display());
                println!("hook crashes  {}", paths.inject_crashes.display());
                println!("control       {}", paths.control_socket.display());
                println!("menu entry    {}", paths.desktop_entry.display());
                println!("autostart     {}", paths.autostart_entry.display());
            }
            ExitCode::SUCCESS
        }

        #[cfg(unix)]
        Command::Hooks {
            check: Some(client),
            ..
        } => check_hooks(&paths, client),
        #[cfg(unix)]
        Command::Hooks { retry: true, .. } => retry_hooks(&paths),
        #[cfg(unix)]
        Command::Hooks { .. } => print_hooks(&paths),
        Command::Sync(command) => run_sync(&paths, command).await,

        Command::Update { check, back } => run_update(&paths, check, back).await,

        Command::Install => run_install(&paths).await,
        Command::Uninstall => match install::uninstall(&paths) {
            Ok(uninstalled) if uninstalled.is_empty() => {
                println!("Nothing to remove; vibecord is not installed.");
                ExitCode::SUCCESS
            }

            Ok(uninstalled) => {
                for path in uninstalled.removed {
                    println!("removed       {}", path.display());
                }

                #[cfg(unix)]
                if let Some(path) = uninstalled.restored {
                    println!("restored      {}", path.display());
                }

                #[cfg(windows)]
                if let Some(key) = uninstalled.unregistered {
                    println!("removed       HKEY_CURRENT_USER\\{key}");
                }

                if let Some(path) = update::remove_builds() {
                    println!("removed       {}", path.display());
                }
                ExitCode::SUCCESS
            }

            Err(error) => report(&error),
        },
    }
}

async fn run_update(paths: &Paths, check: bool, back: bool) -> ExitCode {
    let finished = if back {
        update::go_back(paths).await
    } else {
        update::from_command_line(paths, check).await
    };

    finished.map_or_else(|error| report(&error), |()| ExitCode::SUCCESS)
}

async fn run_install(paths: &Paths) -> ExitCode {
    let replaced = update::installed_commit().await;

    match install::install(paths) {
        Ok(installed) => {
            update::forget_ready_build();
            update::remember_replaced(replaced.as_ref());
            installed.describe();
            ExitCode::SUCCESS
        }

        Err(error) => report(&error),
    }
}

fn syncer(paths: &Paths) -> Result<sync::Syncer, Box<dyn Error>> {
    let config = Config::load(&paths.config_file)?;
    let surface = Surface::from_overrides(&config.surface)?;
    let (metas, documents) = sync::plugin_lists(&vibecord_plugins::builtin(&surface));

    Ok(sync::Syncer::new(
        &paths.data_directory,
        &paths.config_file,
        &paths.plugin_state,
        settings_file::ConfigFileSettings::new(paths.config_file.clone()),
        metas,
        documents,
    )?)
}

fn describe_outcome(outcome: &sync::Outcome) -> String {
    let mut parts = vec![format!("{} setting(s) changed here", outcome.written)];

    if outcome.documents > 0 {
        parts.push(format!(
            "{} plugin document(s) brought in",
            outcome.documents
        ));
    }

    if outcome.pushed {
        parts.push("this machine's settings sent".to_owned());
    }

    if outcome.skipped > 0 {
        parts.push(format!(
            "{} setting(s) this build does not have kept for the others",
            outcome.skipped
        ));
    }

    parts.join(", ")
}

async fn run_sync(paths: &Paths, command: SyncCommand) -> ExitCode {
    let syncer = match syncer(paths) {
        Ok(syncer) => syncer,
        Err(error) => return report(error.as_ref()),
    };

    let discord_closed = !launch::is_running(paths);
    let finished = match command {
        SyncCommand::Login { server } => sync::login(&syncer, &server, discord_closed).await.map(|(user, outcome)| {
            println!("Signed in as Discord user {user}: {}.", describe_outcome(&outcome));
            println!(
                "Settings now sync when vibecord launches and within a minute of a change. A change from another machine takes effect at the next launch."
            );
        }),
        SyncCommand::Now => syncer.sync(discord_closed).await.map(|outcome| {
            println!("Synced: {}.", describe_outcome(&outcome));

            if !discord_closed {
                println!(
                    "Discord is running through vibecord, so other machines' plugin documents (tags, rules, names) come in at its next launch."
                );
            }

            if outcome.written > 0 {
                println!("Restart Discord through vibecord for the changes to take effect.");
            }
        }),
        SyncCommand::Exclude { plugin } => syncer.exclude(&plugin).map(|added| {
            if added {
                println!("{plugin} is left out of sync on this machine; the other machines keep sharing it.");
            } else {
                println!("{plugin} was already left out of sync.");
            }
        }),
        SyncCommand::Include { plugin } => syncer.include(&plugin).map(|removed| {
            if removed {
                println!(
                    "{plugin} is shared again from the next sync. Where this machine and the shared copy differ, the shared value wins."
                );
            } else {
                println!("{plugin} was not left out of sync.");
            }
        }),
        SyncCommand::Status => sync::status(&syncer).map(|status| {
            println!("server        {}", status.server);
            println!("account       Discord user {}", status.user_id);
            println!(
                "device id     {}",
                status.device.as_deref().unwrap_or("unknown")
            );
            println!("revision      {} (generation {})", status.revision, status.generation);
            println!("plugins       {}", status.plugins);
            println!("last synced   {}", describe_time(status.synced_at_ms));
            println!(
                "local changes {}",
                if status.pending { "waiting to be sent" } else { "none" }
            );

            match &status.failure {
                Some(failure) => println!(
                    "last failure  {} at {}",
                    failure.reason,
                    describe_time(failure.at_ms)
                ),
                None => println!("last failure  none"),
            }

            println!(
                "left out      {}",
                if status.excluded.is_empty() {
                    "none".to_owned()
                } else {
                    status.excluded.join(", ")
                }
            );
        }),

        SyncCommand::Devices { action: None } => {
            syncer.devices().await.map(|devices| print_devices(&devices))
        }

        SyncCommand::Devices {
            action: Some(DevicesCommand::Revoke { id }),
        } => syncer.revoke_device(&id).await.map(|()| {
            println!(
                "Signed that device out; it can no longer sync. It keeps the settings it already has and the passphrase's key, so if it was lost, also run `vibecord sync passphrase`."
            );
        }),

        SyncCommand::Passphrase { enter: false } => {
            sync::change_passphrase(&syncer, discord_closed).await.map(|outcome| {
                println!("Synced: {}.", describe_outcome(&outcome));
                println!(
                    "The passphrase is changed. Every other device stops syncing until you run `vibecord sync passphrase --enter` on it; nothing on it is lost."
                );
                println!(
                    "No device was signed out. `vibecord sync devices` lists them, and `vibecord sync devices revoke <id>` signs out one you no longer have."
                );
            })
        }

        SyncCommand::Passphrase { enter: true } => {
            sync::enter_passphrase(&syncer, discord_closed).await.map(|entered| match entered {
                sync::Entered::AlreadyCurrent => {
                    println!("This device already uses the account's current passphrase.");
                }

                sync::Entered::Synced(outcome) => {
                    println!("The new passphrase works here. Synced: {}.", describe_outcome(&outcome));
                }
            })
        }

        SyncCommand::Logout { forget } => sync::logout(&syncer, forget)
            .await
            .map(|outcome| print_logout(&outcome)),
    };

    finished.map_or_else(|error| report(&error), |()| ExitCode::SUCCESS)
}

fn print_logout(outcome: &sync::LogoutOutcome) {
    match outcome {
        sync::LogoutOutcome::Forgotten => {
            println!("Signed out; the server deleted the stored settings and every sign-in.");
        }

        sync::LogoutOutcome::Revoked => {
            println!("Signed out; the server revoked this machine's token.");
        }

        sync::LogoutOutcome::TokenLeft { device: Some(id) } => println!(
            "Signed out here, but the server did not confirm it, so its sign-in for this machine may remain. To remove it, run `vibecord sync devices revoke {id}` on another signed-in machine, or here after signing in again."
        ),

        sync::LogoutOutcome::TokenLeft { device: None } => println!(
            "Signed out here, but the server did not confirm it, so its sign-in for this machine may remain. This machine never learned its device id: on another signed-in machine, or here after signing in again, find it in `vibecord sync devices` by its name and last use, and remove it with `vibecord sync devices revoke <id>`."
        ),
    }
}

fn print_devices(devices: &[sync::Device]) {
    println!(
        "{:<16}  {:<10}  {:<10}  name",
        "id", "signed in", "last used"
    );

    for device in devices {
        println!(
            "{}  {:<10}  {:<10}  {}{}",
            device.id,
            describe_day(device.signed_in_at / SECONDS_PER_DAY),
            device
                .last_used_day
                .map_or_else(|| "unknown".to_owned(), describe_day),
            device.name.as_ref().map_or("unnamed", |name| name.as_str()),
            if device.current {
                " (this machine)"
            } else {
                ""
            }
        );
    }
}

fn describe_day(day: u64) -> String {
    i64::try_from(day.saturating_mul(SECONDS_PER_DAY))
        .ok()
        .and_then(|seconds| jiff::Timestamp::from_second(seconds).ok())
        .map_or_else(
            || "unknown".to_owned(),
            |time| time.strftime("%Y-%m-%d").to_string(),
        )
}

fn describe_time(milliseconds: i64) -> String {
    if milliseconds == 0 {
        return "never".to_owned();
    }

    jiff::Timestamp::from_millisecond(milliseconds)
        .map(|time| time.strftime("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|_| "unknown".to_owned())
}

#[cfg(unix)]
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

    if let Some(crashes) = held_back(&config, paths) {
        println!(
            "The hooks are held back: Discord crashed right after starting with them {crashes} times. They come back when Discord or vibecord updates, or after `vibecord hooks --retry`.\n"
        );
    }

    match InjectReport::load(&paths.inject_status) {
        Err(_) => {
            println!("No hook status yet. Launch Phoenix once with `vibecord run`.");
            ExitCode::SUCCESS
        }

        Ok(report) => {
            print_hook_report(&report);
            ExitCode::SUCCESS
        }
    }
}

#[cfg(unix)]
fn held_back(config: &Config, paths: &Paths) -> Option<u32> {
    let install = phoenix::locate(&config.phoenix).ok()?;
    let guard = CrashGuard::load(&paths.inject_crashes, &install.version_label());

    guard.holds_hooks_back().then(|| guard.crashes())
}

#[cfg(unix)]
fn retry_hooks(paths: &Paths) -> ExitCode {
    let mut guard = CrashGuard::load(&paths.inject_crashes, "");

    match guard.clear() {
        Ok(()) => {
            println!("The next launch uses the in-client hooks.");
            ExitCode::SUCCESS
        }

        Err(source) => report(&LaunchError::CrashRecord {
            path: paths.inject_crashes.clone(),
            source,
        }),
    }
}

#[cfg(unix)]
fn print_hook_report(report: &InjectReport) {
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

        for missing in &hook.missing {
            println!("      missing: {missing}");
        }
    }
}

#[cfg(unix)]
fn check_hooks(paths: &Paths, client: Option<PathBuf>) -> ExitCode {
    let client = match client.map_or_else(|| installed_client(paths), Ok) {
        Ok(client) => client,
        Err(error) => return report(&error),
    };

    match vibecord_inject::check(&client) {
        Err(error) => report(&error),

        Ok(report) => {
            print_hook_report(&report);

            if report.installed() == report.hooks.len() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

#[cfg(unix)]
fn installed_client(paths: &Paths) -> Result<PathBuf, LaunchError> {
    let config = Config::load(&paths.config_file)?;
    let install = phoenix::locate(&config.phoenix)?;

    install.client_binary().ok_or_else(|| {
        LocateError::NoClientBinary {
            root: install.root.clone(),
        }
        .into()
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn forwarded_phoenix_arguments_cannot_grant_temporary_trust() {
        let consent = |args: &[&str]| {
            matches!(
                Cli::try_parse_from(args).unwrap().command,
                Some(Command::Run {
                    temporary_trust: true,
                    ..
                })
            )
        };

        assert!(!consent(&["vibecord", "run"]));
        assert!(!consent(&["vibecord", "run", "--", "--temporary-trust"]));
        assert!(consent(&["vibecord", "run", "--temporary-trust"]));
    }
}

#[cfg(test)]
mod plugin_arguments {
    use super::*;

    fn parse(line: &str) -> Result<Command, clap::Error> {
        Cli::try_parse_from(line.split(' ')).map(|cli| cli.command.unwrap())
    }

    #[test]
    fn plugins_takes_either_a_verb_or_ids_to_list() {
        let listed = parse("vibecord plugins message-logger clear-urls --enabled").unwrap();
        let set = parse("vibecord plugins set message-logger cache_size -5").unwrap();

        assert!(matches!(
            listed,
            Command::Plugins { action: None, ref ids, enabled: true } if ids.len() == 2
        ));
        assert!(matches!(
            set,
            Command::Plugins {
                action: Some(plugins::Action::Set { ref value, .. }),
                ..
            } if value == "-5"
        ));
        assert!(matches!(
            parse("vibecord plugins --enabled enable clear-urls").unwrap(),
            Command::Plugins { action: None, .. }
        ));
    }
}
