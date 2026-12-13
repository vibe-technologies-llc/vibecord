use std::{
    fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use vibecord_sync::is_loopback_host;

const DISCORD_API: &str = "https://discord.com/api/v10";
const DISCORD_AUTHORIZE: &str = "https://discord.com/oauth2/authorize";

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {path} failed")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} is not a valid vibecord-server configuration")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("`public_url` {url} must be an https address (plain http only for this machine)")]
    InsecurePublicUrl { url: String },
    #[error(
        "`listen` {address} is reachable from other machines but `[tls]` is not set; serve TLS or listen on 127.0.0.1 behind a TLS proxy"
    )]
    PlainOnNetwork { address: SocketAddr },
    #[error(
        "`allowed_users` is empty, so no Discord account could use the server; list the user ids that may"
    )]
    NobodyAllowed,
    #[error("`{id}` in `allowed_users` is not a Discord user id")]
    InvalidUserId { id: String },
    #[error("reading the Discord client secret from {path} failed")]
    Secret {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the Discord client secret in {path} is empty")]
    EmptySecret { path: PathBuf },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscordConfig {
    pub client_id: String,
    pub client_secret_file: PathBuf,
    #[serde(default = "default_api")]
    pub api: String,
    #[serde(default = "default_authorize")]
    pub authorize_url: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    pub certificate: PathBuf,
    pub private_key: PathBuf,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub listen: SocketAddr,
    pub public_url: String,
    pub data_dir: PathBuf,
    pub allowed_users: Vec<String>,
    pub discord: DiscordConfig,
    pub tls: Option<TlsConfig>,
}

fn default_api() -> String {
    DISCORD_API.to_owned()
}

fn default_authorize() -> String {
    DISCORD_AUTHORIZE.to_owned()
}

impl ServerConfig {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;

        Self::parse(path, &text)
    }

    pub fn parse(path: &Path, text: &str) -> Result<Self, ConfigError> {
        let mut config: Self = toml::from_str(text).map_err(|source| ConfigError::Parse {
            path: path.to_owned(),
            source,
        })?;

        config.public_url = config.public_url.trim_end_matches('/').to_owned();
        config.validate()?;

        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        let host = self
            .public_url
            .strip_prefix("http://")
            .map(|rest| rest.split(['/', ':']).next().unwrap_or_default());
        let secure = self.public_url.starts_with("https://")
            || host.is_some_and(is_loopback_host)
            || self.public_url.starts_with("http://[::1]");

        if !secure {
            return Err(ConfigError::InsecurePublicUrl {
                url: self.public_url.clone(),
            });
        }

        if self.tls.is_none() && !self.listen.ip().is_loopback() {
            return Err(ConfigError::PlainOnNetwork {
                address: self.listen,
            });
        }

        if self.allowed_users.is_empty() {
            return Err(ConfigError::NobodyAllowed);
        }

        if let Some(id) = self
            .allowed_users
            .iter()
            .find(|id| id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return Err(ConfigError::InvalidUserId { id: id.clone() });
        }

        Ok(())
    }

    pub fn client_secret(&self) -> Result<String, ConfigError> {
        let path = &self.discord.client_secret_file;
        let secret = fs::read_to_string(path).map_err(|source| ConfigError::Secret {
            path: path.clone(),
            source,
        })?;
        let secret = secret.trim().to_owned();

        if secret.is_empty() {
            return Err(ConfigError::EmptySecret { path: path.clone() });
        }

        Ok(secret)
    }

    pub fn allows(&self, user_id: &str) -> bool {
        self.allowed_users.iter().any(|allowed| allowed == user_id)
    }

    pub fn callback_url(&self) -> String {
        format!("{}{}", self.public_url, vibecord_sync::CALLBACK_ROUTE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<ServerConfig, ConfigError> {
        ServerConfig::parse(Path::new("server.toml"), text)
    }

    const VALID: &str = r#"
        listen = "127.0.0.1:8471"
        public_url = "https://sync.example.org/"
        data_dir = "/var/lib/vibecord-server"
        allowed_users = ["123456789012345678"]

        [discord]
        client_id = "1"
        client_secret_file = "/etc/vibecord-server/secret"
    "#;

    #[test]
    fn a_server_behind_a_tls_proxy_loads_with_discords_defaults() {
        let config = parse(VALID).unwrap();

        assert_eq!(config.public_url, "https://sync.example.org");
        assert_eq!(
            config.callback_url(),
            "https://sync.example.org/v1/oauth/callback"
        );
        assert_eq!(config.discord.api, DISCORD_API);
        assert!(config.allows("123456789012345678"));
        assert!(!config.allows("1"));
    }

    #[test]
    fn unsafe_or_empty_setups_are_refused() {
        let plain_url = VALID.replace("https://sync.example.org/", "http://sync.example.org");
        let open_listen = VALID.replace("127.0.0.1:8471", "0.0.0.0:8471");
        let nobody = VALID.replace(r#"["123456789012345678"]"#, "[]");
        let named = VALID.replace("123456789012345678", "tecnio");
        let typo = format!("{VALID}\nlisten_on = 1");

        assert!(matches!(
            parse(&plain_url),
            Err(ConfigError::InsecurePublicUrl { .. })
        ));
        assert!(matches!(
            parse(&open_listen),
            Err(ConfigError::PlainOnNetwork { .. })
        ));
        assert!(matches!(parse(&nobody), Err(ConfigError::NobodyAllowed)));
        assert!(matches!(
            parse(&named),
            Err(ConfigError::InvalidUserId { .. })
        ));
        assert!(matches!(parse(&typo), Err(ConfigError::Parse { .. })));
        assert!(
            parse(&VALID.replace("https://sync.example.org/", "http://127.0.0.1:8471")).is_ok()
        );
    }
}
