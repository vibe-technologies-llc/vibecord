use std::collections::BTreeMap;

use serde::Deserialize;

use crate::{HostPattern, HostPatternError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportCompression {
    ZstdStream,
    ZlibStream,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GatewayQuery {
    pub encoding_param: String,
    pub compress_param: String,
    pub default_encoding: String,
    pub bridged_encoding: String,
    pub etf_encoding: String,
    pub upstream_compression: String,
}

impl Default for GatewayQuery {
    fn default() -> Self {
        Self {
            encoding_param: "encoding".into(),
            compress_param: "compress".into(),
            default_encoding: "json".into(),
            bridged_encoding: "json".into(),
            etf_encoding: "etf".into(),
            upstream_compression: "zlib-stream".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MediaHosts {
    pub cdn: String,
    pub media_proxy: String,
}

impl Default for MediaHosts {
    fn default() -> Self {
        Self {
            cdn: "cdn.discordapp.com".into(),
            media_proxy: "media.discordapp.net".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LinkHosts {
    pub canonical: String,
    pub aliases: Vec<String>,
}

impl Default for LinkHosts {
    fn default() -> Self {
        Self {
            canonical: "discord.com".into(),
            aliases: vec![
                "ptb.discord.com".into(),
                "canary.discord.com".into(),
                "discordapp.com".into(),
                "ptb.discordapp.com".into(),
                "canary.discordapp.com".into(),
                "www.discord.com".into(),
            ],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LocalRpc {
    pub socket_prefix: String,
    pub ports: Vec<u16>,
}

impl LocalRpc {
    pub fn ports_env(&self) -> String {
        self.ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }
}

impl Default for LocalRpc {
    fn default() -> Self {
        Self {
            socket_prefix: "discord-ipc-".into(),
            ports: (6463..=6472).collect(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SurfaceOverrides {
    pub intercept_hosts: Option<Vec<String>>,
    pub extra_intercept_hosts: Vec<String>,
    pub crash_report_hosts: Option<Vec<String>>,
    pub gateway_hosts: Option<Vec<String>>,
    pub voice_hosts: Option<Vec<String>>,
    pub gateway_query: Option<GatewayQuery>,
    pub gateway_compressions: Option<BTreeMap<String, TransportCompression>>,
    pub media_hosts: Option<MediaHosts>,
    pub link_hosts: Option<LinkHosts>,
    pub local_rpc: Option<LocalRpc>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SurfaceError {
    #[error("invalid host in `surface.{field}`")]
    InvalidHost {
        field: &'static str,
        #[source]
        source: HostPatternError,
    },
}

const DEFAULT_INTERCEPT: &[&str] = &["discord.com"];
const DEFAULT_CRASH_REPORT: &[&str] = &["*.sentry.io"];
const DEFAULT_GATEWAY: &[&str] = &["gateway.discord.gg", "gateway-*.discord.gg"];
const DEFAULT_VOICE: &[&str] = &["*.discord.media"];
const DEFAULT_COMPRESSIONS: &[(&str, TransportCompression)] = &[
    ("zstd-stream", TransportCompression::ZstdStream),
    ("zlib-stream", TransportCompression::ZlibStream),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Surface {
    intercept: Vec<HostPattern>,
    crash_report: Vec<HostPattern>,
    gateway: Vec<HostPattern>,
    voice: Vec<HostPattern>,
    pub gateway_query: GatewayQuery,
    pub compressions: BTreeMap<String, TransportCompression>,
    pub media: MediaHosts,
    pub links: LinkHosts,
    pub local_rpc: LocalRpc,
}

impl Default for Surface {
    fn default() -> Self {
        Self::from_overrides(&SurfaceOverrides::default())
            .expect("built-in surface patterns are valid")
    }
}

impl Surface {
    pub fn from_overrides(overrides: &SurfaceOverrides) -> Result<Self, SurfaceError> {
        let mut intercept = match &overrides.intercept_hosts {
            Some(hosts) => parse_all("intercept_hosts", hosts)?,
            None => parse_all("intercept_hosts", DEFAULT_INTERCEPT)?,
        };

        intercept.extend(parse_all(
            "extra_intercept_hosts",
            &overrides.extra_intercept_hosts,
        )?);

        let crash_report = match &overrides.crash_report_hosts {
            Some(hosts) => parse_all("crash_report_hosts", hosts)?,
            None => parse_all("crash_report_hosts", DEFAULT_CRASH_REPORT)?,
        };

        let gateway = match &overrides.gateway_hosts {
            Some(hosts) => parse_all("gateway_hosts", hosts)?,
            None => parse_all("gateway_hosts", DEFAULT_GATEWAY)?,
        };

        let voice = match &overrides.voice_hosts {
            Some(hosts) => parse_all("voice_hosts", hosts)?,
            None => parse_all("voice_hosts", DEFAULT_VOICE)?,
        };

        for pattern in crash_report.iter().chain(&gateway) {
            if !intercept.contains(pattern) {
                intercept.push(pattern.clone());
            }
        }

        let compressions = overrides.gateway_compressions.clone().unwrap_or_else(|| {
            DEFAULT_COMPRESSIONS
                .iter()
                .map(|(name, compression)| ((*name).to_owned(), *compression))
                .collect()
        });

        Ok(Self {
            intercept,
            crash_report,
            gateway,
            voice,
            gateway_query: overrides.gateway_query.clone().unwrap_or_default(),
            compressions,
            media: overrides.media_hosts.clone().unwrap_or_default(),
            links: overrides.link_hosts.clone().unwrap_or_default(),
            local_rpc: overrides.local_rpc.clone().unwrap_or_default(),
        })
    }

    pub fn intercept_also(&mut self, host: &str) -> Result<(), SurfaceError> {
        for pattern in parse_all("plugin intercept_hosts", &[host])? {
            if !self.intercept.contains(&pattern) {
                self.intercept.push(pattern);
            }
        }

        Ok(())
    }

    pub fn intercept_patterns(&self) -> &[HostPattern] {
        &self.intercept
    }

    pub fn gateway_patterns(&self) -> &[HostPattern] {
        &self.gateway
    }

    pub fn crash_report_patterns(&self) -> &[HostPattern] {
        &self.crash_report
    }

    pub fn is_crash_report(&self, host: &str) -> bool {
        self.crash_report
            .iter()
            .any(|pattern| pattern.matches(host))
    }

    pub fn intercepts(&self, host: &str) -> bool {
        self.intercept.iter().any(|pattern| pattern.matches(host))
    }

    pub fn is_voice(&self, host: &str) -> bool {
        self.voice.iter().any(|pattern| pattern.matches(host))
    }

    pub fn is_gateway(&self, host: &str) -> bool {
        self.gateway.iter().any(|pattern| pattern.matches(host))
    }

    pub fn compression(&self, name: &str) -> Option<TransportCompression> {
        self.compressions.get(name).copied()
    }

    pub fn certificate_domains(&self) -> Vec<String> {
        let mut domains: Vec<String> = self
            .intercept
            .iter()
            .map(|pattern| pattern.domain().to_owned())
            .collect();

        domains.sort();
        domains.dedup();

        let covered = |domain: &String, others: &[String]| {
            others.iter().any(|other| {
                domain.len() > other.len()
                    && domain.ends_with(other.as_str())
                    && domain.as_bytes()[domain.len() - other.len() - 1] == b'.'
            })
        };

        domains
            .iter()
            .filter(|domain| !covered(domain, &domains))
            .cloned()
            .collect()
    }

    pub fn intercept_env(&self) -> String {
        self.intercept
            .iter()
            .map(HostPattern::as_str)
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn parse_all(
    field: &'static str,
    hosts: &[impl AsRef<str>],
) -> Result<Vec<HostPattern>, SurfaceError> {
    hosts
        .iter()
        .map(|host| {
            host.as_ref()
                .parse()
                .map_err(|source| SurfaceError::InvalidHost { field, source })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_cover_api_gateway_and_telemetry() {
        let surface = Surface::default();

        assert!(surface.intercepts("discord.com"));
        assert!(surface.intercepts("gateway.discord.gg"));
        assert!(surface.intercepts("gateway-us-east1-b.discord.gg"));
        assert!(surface.intercepts("o64374.ingest.us.sentry.io"));
        assert!(!surface.intercepts("cdn.discordapp.com"));
        assert!(!surface.intercepts("remote-auth-gateway.discord.gg"));
        assert!(surface.is_gateway("gateway-us-east1-b.discord.gg"));
        assert!(!surface.is_gateway("discord.com"));
        assert!(surface.is_crash_report("o64374.ingest.us.sentry.io"));
        assert!(!surface.is_crash_report("discord.com"));
        assert_eq!(surface.media.cdn, "cdn.discordapp.com");
        assert_eq!(surface.links.canonical, "discord.com");
        assert_eq!(surface.local_rpc.socket_prefix, "discord-ipc-");
        assert_eq!(
            surface.local_rpc.ports_env(),
            "6463,6464,6465,6466,6467,6468,6469,6470,6471,6472"
        );
        assert!(
            surface
                .links
                .aliases
                .contains(&"canary.discord.com".to_owned())
        );
        assert_eq!(
            surface.compression("zstd-stream"),
            Some(TransportCompression::ZstdStream)
        );
        assert_eq!(surface.compression("brotli-stream"), None);
        assert_eq!(
            surface.certificate_domains(),
            vec!["discord.com", "discord.gg", "sentry.io"]
        );
    }

    #[test]
    fn overrides_replace_or_extend_defaults() {
        let overrides: SurfaceOverrides = toml::from_str(
            r#"
            extra_intercept_hosts = ["canary.discord.com"]
            gateway_hosts = ["gw*.discord.gg"]
            crash_report_hosts = ["*.crashes.example.com"]

            [media_hosts]
            cdn = "cdn.example.com"

            [local_rpc]
            ports = [7000]

            [gateway_compressions]
            zstd-stream-v2 = "zstd-stream"
            "#,
        )
        .unwrap();

        let surface = Surface::from_overrides(&overrides).unwrap();

        assert!(surface.intercepts("canary.discord.com"));
        assert!(surface.intercepts("gw2.discord.gg"));
        assert!(surface.is_gateway("gw2.discord.gg"));
        assert!(!surface.is_gateway("gateway.discord.gg"));
        assert!(surface.intercepts("a.crashes.example.com"));
        assert!(!surface.intercepts("o1.ingest.sentry.io"));
        assert_eq!(surface.media.cdn, "cdn.example.com");
        assert_eq!(surface.media.media_proxy, "media.discordapp.net");
        assert_eq!(surface.local_rpc.socket_prefix, "discord-ipc-");
        assert_eq!(surface.local_rpc.ports, vec![7000]);
        assert_eq!(
            surface.compression("zstd-stream-v2"),
            Some(TransportCompression::ZstdStream)
        );
        assert_eq!(surface.compression("zstd-stream"), None);
    }

    #[test]
    fn invalid_overrides_name_the_field() {
        let overrides = SurfaceOverrides {
            extra_intercept_hosts: vec!["*.gg".into()],
            ..SurfaceOverrides::default()
        };

        assert_eq!(
            Surface::from_overrides(&overrides),
            Err(SurfaceError::InvalidHost {
                field: "extra_intercept_hosts",
                source: HostPatternError::WildcardTooBroad("*.gg".into())
            })
        );
    }

    #[test]
    fn env_round_trips_through_patterns() {
        let surface = Surface::default();
        let parsed: Vec<HostPattern> = surface
            .intercept_env()
            .split(',')
            .map(|text| text.parse().unwrap())
            .collect();

        assert_eq!(parsed, surface.intercept_patterns());
    }
}
