use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::install::exec_argument;

pub const ORIGINAL_EXEC_KEY: &str = "X-Vibecord-Original-Exec";
const EXEC_KEY: &str = "Exec";
const STAGING_SUFFIX: &str = ".vibecord-new";

#[derive(Debug, thiserror::Error)]
pub enum AutostartError {
    #[error("reading the autostart entry {path} failed")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("writing the autostart entry {path} failed")]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutostartState {
    Missing,
    ThroughVibecord { original: String },
    Direct { exec: String },
}

fn value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let (name, value) = line.split_once('=')?;

    (name.trim_end() == key).then(|| value.trim_start())
}

fn exec_of(contents: &str) -> Option<&str> {
    contents.lines().find_map(|line| value(line, EXEC_KEY))
}

fn original_of(contents: &str) -> Option<&str> {
    contents
        .lines()
        .find_map(|line| value(line, ORIGINAL_EXEC_KEY))
}

fn arguments_of(exec: &str) -> &str {
    let exec = exec.trim();

    let rest = match exec.strip_prefix('"') {
        Some(quoted) => {
            let mut escaped = false;

            let end = quoted.char_indices().find_map(|(at, character)| {
                let closes = character == '"' && !escaped;

                escaped = character == '\\' && !escaped;
                closes.then_some(at + 1)
            });

            end.map_or("", |end| &quoted[end..])
        }
        None => exec.split_once(' ').map_or("", |(_, rest)| rest),
    };

    rest.trim()
}

pub fn vibecord_exec(vibecord: &Path, original: &str) -> String {
    let arguments = arguments_of(original);
    let program = exec_argument(vibecord);

    if arguments.is_empty() {
        format!("{program} run")
    } else {
        format!("{program} run -- {arguments}")
    }
}

pub fn starts_discord(contents: &str) -> bool {
    exec_of(contents).is_some_and(|exec| {
        let program = exec.trim_start_matches('"');
        let program = program.split(['"', ' ']).next().unwrap_or_default();

        Path::new(program)
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("discord"))
    })
}

pub fn state_of(contents: &str) -> AutostartState {
    match (original_of(contents), exec_of(contents)) {
        (Some(original), _) => AutostartState::ThroughVibecord {
            original: original.to_owned(),
        },
        (None, exec) => AutostartState::Direct {
            exec: exec.unwrap_or_default().to_owned(),
        },
    }
}

fn rewrite_lines(contents: &str, mut line_for: impl FnMut(&str) -> Option<String>) -> String {
    let mut rewritten: String = contents
        .lines()
        .filter_map(|line| line_for(line).map(|line| line + "\n"))
        .collect();

    if !contents.ends_with('\n') && rewritten.ends_with('\n') {
        rewritten.pop();
    }

    rewritten
}

pub fn redirect(contents: &str, vibecord: &Path) -> Option<String> {
    let AutostartState::Direct { exec } = state_of(contents) else {
        return None;
    };

    if exec.is_empty() {
        return None;
    }

    let replacement = vibecord_exec(vibecord, &exec);

    Some(rewrite_lines(contents, |line| {
        Some(if value(line, EXEC_KEY).is_some() {
            format!("{EXEC_KEY}={replacement}\n{ORIGINAL_EXEC_KEY}={exec}")
        } else {
            line.to_owned()
        })
    }))
}

pub fn restore(contents: &str) -> Option<String> {
    let original = original_of(contents)?.to_owned();

    Some(rewrite_lines(contents, |line| {
        if value(line, ORIGINAL_EXEC_KEY).is_some() {
            None
        } else if value(line, EXEC_KEY).is_some() {
            Some(format!("{EXEC_KEY}={original}"))
        } else {
            Some(line.to_owned())
        }
    }))
}

fn read(path: &Path) -> Result<Option<String>, AutostartError> {
    match fs::read_to_string(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(AutostartError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

fn write(path: &Path, contents: &str) -> Result<(), AutostartError> {
    let mut staging = path.as_os_str().to_owned();

    staging.push(STAGING_SUFFIX);

    let failed = |source| AutostartError::Write {
        path: path.to_owned(),
        source,
    };

    fs::write(&staging, contents).map_err(failed)?;
    fs::rename(&staging, path).map_err(failed)
}

pub fn state(path: &Path) -> Result<AutostartState, AutostartError> {
    Ok(read(path)?.map_or(AutostartState::Missing, |contents| state_of(&contents)))
}

fn update(
    path: &Path,
    change: impl FnOnce(&str) -> Option<String>,
) -> Result<bool, AutostartError> {
    let Some(contents) = read(path)? else {
        return Ok(false);
    };
    let Some(changed) = change(&contents) else {
        return Ok(false);
    };

    write(path, &changed)?;

    Ok(true)
}

pub fn take_over(path: &Path, vibecord: &Path) -> Result<bool, AutostartError> {
    update(path, |contents| redirect(contents, vibecord))
}

pub fn give_back(path: &Path) -> Result<bool, AutostartError> {
    update(path, restore)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHOENIX_ENTRY: &str = "[Desktop Entry]\nType=Application\nExec=/usr/share/discord/discord\nHidden=false\nNoDisplay=false\nName=Discord\nIcon=discord\nComment=Text and voice chat for gamers.\nX-GNOME-Autostart-enabled=true\n";
    const VIBECORD: &str = "/home/user/.local/share/vibecord/bin/vibecord";

    #[test]
    fn phoenix_entry_starts_through_vibecord_and_comes_back_unchanged() {
        let redirected = redirect(PHOENIX_ENTRY, Path::new(VIBECORD)).unwrap();

        let restored = restore(&redirected).unwrap();

        assert!(redirected.contains(&format!("\nExec=\"{VIBECORD}\" run\n")));
        assert!(redirected.contains("\nX-Vibecord-Original-Exec=/usr/share/discord/discord\n"));
        assert!(redirected.ends_with("X-GNOME-Autostart-enabled=true\n"));
        assert_eq!(
            state_of(&redirected),
            AutostartState::ThroughVibecord {
                original: "/usr/share/discord/discord".to_owned()
            }
        );
        assert_eq!(redirect(&redirected, Path::new(VIBECORD)), None);
        assert_eq!(restored, PHOENIX_ENTRY);
        assert_eq!(restore(PHOENIX_ENTRY), None);
    }

    #[test]
    fn phoenix_arguments_are_kept() {
        let plain = vibecord_exec(Path::new(VIBECORD), "/usr/bin/discord --start-minimized");
        let quoted = vibecord_exec(
            Path::new(VIBECORD),
            "\"/opt/Dis \\\"cord\\\"/discord\" --start-minimized",
        );
        let bare = vibecord_exec(Path::new(VIBECORD), "\"/opt/discord\"");

        assert_eq!(plain, format!("\"{VIBECORD}\" run -- --start-minimized"));
        assert_eq!(quoted, format!("\"{VIBECORD}\" run -- --start-minimized"));
        assert_eq!(bare, format!("\"{VIBECORD}\" run"));
    }

    #[test]
    fn recognises_entries_that_start_discord() {
        assert!(starts_discord(PHOENIX_ENTRY));
        assert!(starts_discord(
            "[Desktop Entry]\nExec=\"/opt/Discord/Discord\" --start-minimized\n"
        ));
        assert!(!starts_discord(
            "[Desktop Entry]\nExec=/usr/bin/mullvad-vpn\n"
        ));
        assert!(!starts_discord(
            "[Desktop Entry]\nExec=/usr/bin/discord-bot-runner\n"
        ));
    }

    #[test]
    fn an_entry_without_exec_is_left_alone() {
        let entry = "[Desktop Entry]\nName=Discord\n";

        assert_eq!(redirect(entry, Path::new(VIBECORD)), None);
        assert_eq!(
            state_of(entry),
            AutostartState::Direct {
                exec: String::new()
            }
        );
    }

    #[test]
    fn takes_over_and_gives_back_the_file() {
        let directory =
            std::env::temp_dir().join(format!("vibecord-autostart-{}", std::process::id()));
        let entry = directory.join("discord.desktop");

        fs::create_dir_all(&directory).unwrap();

        let missing = take_over(&entry, Path::new(VIBECORD)).unwrap();

        fs::write(&entry, PHOENIX_ENTRY).unwrap();

        let taken = take_over(&entry, Path::new(VIBECORD)).unwrap();
        let again = take_over(&entry, Path::new(VIBECORD)).unwrap();
        let through = state(&entry).unwrap();
        let given = give_back(&entry).unwrap();
        let restored = fs::read_to_string(&entry).unwrap();

        let _ = fs::remove_dir_all(&directory);

        assert!(!missing);
        assert!(taken);
        assert!(!again);
        assert!(matches!(through, AutostartState::ThroughVibecord { .. }));
        assert!(given);
        assert_eq!(restored, PHOENIX_ENTRY);
    }
}
