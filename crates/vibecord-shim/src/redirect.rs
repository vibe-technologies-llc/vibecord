use std::{
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
};

use vibecord_surface::{HostPattern, INTERCEPTED_PORT, SHIM_SENTINEL_ADDRESS, path_in_install};

pub fn target_root() -> Option<PathBuf> {
    std::env::var_os(vibecord_surface::SHIM_TARGET_ROOT_ENV).map(PathBuf::from)
}

pub fn executable() -> Option<PathBuf> {
    std::fs::read_link("/proc/self/exe").ok()
}

pub fn is_outside_target(target_root: Option<&Path>, executable: Option<&Path>) -> bool {
    target_root.is_some_and(|root| {
        !executable.is_some_and(|executable| path_in_install(root, executable).is_some())
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Redirect {
    proxy_port: u16,
    intercept: Vec<HostPattern>,
}

impl Redirect {
    pub fn from_parts(
        proxy_port: &str,
        intercept: &str,
        target_root: Option<&Path>,
        executable: Option<&Path>,
    ) -> Option<Self> {
        if is_outside_target(target_root, executable) {
            return None;
        }

        Some(Self {
            proxy_port: proxy_port.parse().ok()?,
            intercept: intercept
                .split(',')
                .filter_map(|pattern| pattern.parse().ok())
                .collect(),
        })
    }

    pub fn from_environment() -> Option<Self> {
        let target_root = target_root();
        let executable = executable();

        Self::from_parts(
            &std::env::var(vibecord_surface::SHIM_PROXY_PORT_ENV).ok()?,
            &std::env::var(vibecord_surface::SHIM_INTERCEPT_ENV).ok()?,
            target_root.as_deref(),
            executable.as_deref(),
        )
    }

    pub fn proxy_port(&self) -> u16 {
        self.proxy_port
    }

    pub fn intercepts(&self, host: &str) -> bool {
        self.intercept.iter().any(|pattern| pattern.matches(host))
    }

    pub fn rewrite(&self, destination: SocketAddrV4) -> Option<SocketAddrV4> {
        (destination.ip().octets() == SHIM_SENTINEL_ADDRESS
            && destination.port() == INTERCEPTED_PORT)
            .then(|| SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.proxy_port))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redirect() -> Redirect {
        Redirect::from_parts(
            "4242",
            "discord.com,gateway-*.discord.gg,not a host",
            None,
            None,
        )
        .unwrap()
    }

    #[test]
    fn matches_configured_hosts_and_skips_invalid_patterns() {
        let redirect = redirect();

        assert!(redirect.intercepts("discord.com"));
        assert!(redirect.intercepts("gateway-us-east1-b.discord.gg"));
        assert!(!redirect.intercepts("cdn.discordapp.com"));
        assert_eq!(redirect.intercept.len(), 2);
    }

    #[test]
    fn rewrites_only_sentinel_https_connections() {
        let redirect = redirect();
        let sentinel = Ipv4Addr::from(SHIM_SENTINEL_ADDRESS);

        assert_eq!(
            redirect.rewrite(SocketAddrV4::new(sentinel, 443)),
            Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4242))
        );
        assert_eq!(redirect.rewrite(SocketAddrV4::new(sentinel, 80)), None);
        assert_eq!(
            redirect.rewrite(SocketAddrV4::new(Ipv4Addr::new(162, 159, 128, 233), 443)),
            None
        );
    }

    #[test]
    fn stays_inert_outside_the_target_install() {
        let root = Path::new("/home/u/.config/discord/phoenix-2.0.1");
        let phoenix = root.join("bin/discord-phoenix");
        let helper = root.join("lib/discord-phoenix/discord_media");
        let updated = Path::new("/home/u/.config/discord/phoenix-2.0.10/bin/discord-phoenix");
        let electron = Path::new("/home/u/.config/discord/app-1.0.175/Discord");
        let browser = Path::new("/usr/bin/firefox");

        assert!(Redirect::from_parts("1", "discord.com", Some(root), Some(&phoenix)).is_some());
        assert!(Redirect::from_parts("1", "discord.com", Some(root), Some(&helper)).is_some());
        assert!(Redirect::from_parts("1", "discord.com", Some(root), Some(updated)).is_some());
        assert!(Redirect::from_parts("1", "discord.com", Some(root), Some(electron)).is_none());
        assert!(Redirect::from_parts("1", "discord.com", Some(root), Some(browser)).is_none());
        assert!(Redirect::from_parts("1", "discord.com", Some(root), None).is_none());
        assert!(Redirect::from_parts("not-a-port", "discord.com", None, None).is_none());
    }

    #[test]
    fn sentinel_host_and_address_agree() {
        assert_eq!(
            vibecord_surface::SHIM_SENTINEL_HOST
                .parse::<Ipv4Addr>()
                .unwrap()
                .octets(),
            SHIM_SENTINEL_ADDRESS
        );
    }
}
