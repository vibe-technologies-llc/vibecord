use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

pub const INSTALL_PREFIX: &str = "phoenix-";
pub const CLIENT_HELPER_ARGUMENTS: [&str; 2] = ["--phoenix-linux-relaunch", "--gst-vulkan-probe"];

pub fn install_version(directory: &str) -> Option<Vec<u64>> {
    directory
        .strip_prefix(INSTALL_PREFIX)?
        .split('.')
        .map(|part| part.parse().ok())
        .collect()
}

fn is_versioned(directory: &OsStr) -> bool {
    directory.to_str().and_then(install_version).is_some()
}

pub fn path_in_install(root: &Path, executable: &Path) -> Option<PathBuf> {
    if let Ok(inside) = executable.strip_prefix(root) {
        return Some(inside.to_owned());
    }

    let siblings = root
        .file_name()
        .filter(|name| is_versioned(name))
        .and_then(|_| root.parent())?;
    let mut below = executable.strip_prefix(siblings).ok()?.components();

    below
        .next()
        .is_some_and(|directory| is_versioned(directory.as_os_str()))
        .then(|| below.as_path().to_owned())
}

pub fn is_same_client(root: &Path, client: &Path, executable: &Path) -> bool {
    executable == client
        || path_in_install(root, client)
            .zip(path_in_install(root, executable))
            .is_some_and(|(client, executable)| client == executable)
}

pub fn starts_a_helper(first_argument: &OsStr) -> bool {
    CLIENT_HELPER_ARGUMENTS
        .iter()
        .any(|helper| first_argument == *helper)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/home/someone/.config/discord/phoenix-2.0.101652";
    const CLIENT: &str = "/home/someone/.config/discord/phoenix-2.0.101652/bin/discord-phoenix";

    fn inside(executable: &str) -> Option<PathBuf> {
        path_in_install(Path::new(ROOT), Path::new(executable))
    }

    #[test]
    fn a_build_installed_beside_the_launched_one_is_the_same_discord() {
        assert_eq!(inside(CLIENT), Some("bin/discord-phoenix".into()));
        assert_eq!(
            inside("/home/someone/.config/discord/phoenix-2.0.101989/bin/discord-phoenix"),
            Some("bin/discord-phoenix".into())
        );
        assert_eq!(
            inside("/home/someone/.config/discord/app-1.0.175/Discord"),
            None
        );
        assert_eq!(
            inside("/home/someone/.config/discord/phoenix/bin/discord-phoenix"),
            None
        );
        assert_eq!(inside("/usr/bin/firefox"), None);
    }

    #[test]
    fn an_unversioned_root_has_no_siblings() {
        let root = Path::new("/opt/phoenix-nightly");

        assert_eq!(
            path_in_install(root, Path::new("/opt/phoenix-2.0.1/bin/discord-phoenix")),
            None
        );
        assert_eq!(
            path_in_install(root, Path::new("/opt/phoenix-nightly/bin/curl")),
            Some("bin/curl".into())
        );
    }

    #[test]
    fn only_the_client_binary_of_another_build_is_the_client() {
        let same = |executable: &str| {
            is_same_client(Path::new(ROOT), Path::new(CLIENT), Path::new(executable))
        };

        assert!(same(CLIENT));
        assert!(same(
            "/home/someone/.config/discord/phoenix-2.0.101989/bin/discord-phoenix"
        ));
        assert!(!same(
            "/home/someone/.config/discord/phoenix-2.0.101989/lib/discord-phoenix/video-codec-probe"
        ));
        assert!(!same("/home/someone/.config/discord/discord-phoenix"));
    }

    #[test]
    fn helpers_started_from_the_client_binary_are_known_by_their_argument() {
        assert!(starts_a_helper(OsStr::new("--phoenix-linux-relaunch")));
        assert!(!starts_a_helper(OsStr::new("discord://-/channels/@me")));
    }
}
