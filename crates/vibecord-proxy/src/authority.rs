use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::Mutex;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
    GeneralSubtree, IsCa, Issuer, KeyUsagePurpose, NameConstraints,
};
use rustls::{
    ServerConfig,
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer},
};
use time::{Duration, OffsetDateTime};

use crate::signing::{EcdsaKey, KeyError, random_serial};

pub const AUTHORITY_NAME: &str = "vibecord local interception authority";
const AUTHORITY_VALIDITY: Duration = Duration::days(825);
const SESSION_VALIDITY: Duration = Duration::days(7);
const LEAF_VALIDITY: Duration = Duration::days(30);
const CLOCK_SKEW: Duration = Duration::days(1);
const HTTP1_ALPN: &[u8] = b"http/1.1";

#[derive(Debug, thiserror::Error)]
pub enum AuthorityError {
    #[error("reading the authority key {path} failed")]
    ReadKey {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("writing the authority key {path} failed")]
    WriteKey {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the authority key {path} is not a valid PEM private key")]
    ParseKey {
        path: PathBuf,
        #[source]
        source: KeyError,
    },
    #[error("generating a key pair failed")]
    GenerateKey(#[source] KeyError),
    #[error("encoding a private key failed")]
    EncodeKey(#[source] KeyError),
    #[error("choosing a certificate serial number failed")]
    Serial(#[source] KeyError),
    #[error("building the authority certificate failed")]
    AuthorityCertificate(#[source] rcgen::Error),
    #[error("issuing a certificate for {host} failed")]
    LeafCertificate {
        host: String,
        #[source]
        source: rcgen::Error,
    },
    #[error("{host} is outside the domains this authority may sign for")]
    HostNotPermitted { host: String },
    #[error("building the TLS server configuration for {host} failed")]
    ServerConfig {
        host: String,
        #[source]
        source: rustls::Error,
    },
}

pub struct CertificateAuthority {
    issuer: Issuer<'static, EcdsaKey>,
    certificate: CertificateDer<'static>,
    certificate_pem: String,
    leaf_key: EcdsaKey,
    leaf_key_der: PrivateKeyDer<'static>,
    permitted_domains: Vec<String>,
    provider: Arc<CryptoProvider>,
    configs: Mutex<HashMap<String, Arc<ServerConfig>>>,
}

impl CertificateAuthority {
    pub fn load_or_create(
        key_path: &Path,
        permitted_domains: Vec<String>,
    ) -> Result<Self, AuthorityError> {
        let key = match fs::read_to_string(key_path) {
            Ok(pem) => EcdsaKey::from_pem(&pem).map_err(|source| AuthorityError::ParseKey {
                path: key_path.to_owned(),
                source,
            })?,

            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let key = EcdsaKey::generate().map_err(AuthorityError::GenerateKey)?;
                let pem = key.pkcs8_pem().map_err(AuthorityError::EncodeKey)?;

                write_private(key_path, pem.as_bytes())?;
                key
            }

            Err(source) => {
                return Err(AuthorityError::ReadKey {
                    path: key_path.to_owned(),
                    source,
                });
            }
        };

        Self::from_key(key, permitted_domains, AUTHORITY_VALIDITY)
    }

    pub fn ephemeral(permitted_domains: Vec<String>) -> Result<Self, AuthorityError> {
        Self::from_key(
            EcdsaKey::generate().map_err(AuthorityError::GenerateKey)?,
            permitted_domains,
            SESSION_VALIDITY,
        )
    }

    fn from_key(
        key: EcdsaKey,
        permitted_domains: Vec<String>,
        validity: Duration,
    ) -> Result<Self, AuthorityError> {
        let now = OffsetDateTime::now_utc();

        let mut params = CertificateParams::default();

        params.distinguished_name = distinguished_name(AUTHORITY_NAME);
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        params.name_constraints = Some(NameConstraints {
            permitted_subtrees: permitted_domains
                .iter()
                .cloned()
                .map(GeneralSubtree::DnsName)
                .collect(),
            excluded_subtrees: Vec::new(),
        });
        params.not_before = now - CLOCK_SKEW;
        params.not_after = now + validity;
        params.serial_number = Some(random_serial().map_err(AuthorityError::Serial)?);

        let certificate = params
            .self_signed(&key)
            .map_err(AuthorityError::AuthorityCertificate)?;
        let leaf_key = EcdsaKey::generate().map_err(AuthorityError::GenerateKey)?;
        let leaf_key_der = leaf_key.pkcs8_der().map_err(AuthorityError::EncodeKey)?;

        Ok(Self {
            certificate_pem: certificate.pem(),
            certificate: certificate.der().clone(),
            issuer: Issuer::new(params, key),
            leaf_key,
            leaf_key_der,
            permitted_domains,
            provider: crate::crypto::provider(),
            configs: Mutex::new(HashMap::new()),
        })
    }

    pub fn certificate_pem(&self) -> &str {
        &self.certificate_pem
    }

    pub fn certificate_der(&self) -> &CertificateDer<'static> {
        &self.certificate
    }

    pub fn permits(&self, host: &str) -> bool {
        self.permitted_domains.iter().any(|domain| {
            host == domain
                || host
                    .strip_suffix(domain.as_str())
                    .is_some_and(|prefix| prefix.ends_with('.'))
        })
    }

    pub fn server_config(&self, host: &str) -> Result<Arc<ServerConfig>, AuthorityError> {
        let host = host.to_ascii_lowercase();

        if let Some(config) = self.configs.lock().get(&host) {
            return Ok(Arc::clone(config));
        }

        if !self.permits(&host) {
            return Err(AuthorityError::HostNotPermitted { host });
        }

        let config = Arc::new(self.issue(&host)?);

        self.configs.lock().insert(host, Arc::clone(&config));

        Ok(config)
    }

    fn issue(&self, host: &str) -> Result<ServerConfig, AuthorityError> {
        let leaf_error = |source| AuthorityError::LeafCertificate {
            host: host.to_owned(),
            source,
        };
        let now = OffsetDateTime::now_utc();

        let mut params = CertificateParams::new(vec![host.to_owned()]).map_err(leaf_error)?;

        params.distinguished_name = distinguished_name(host);
        params.is_ca = IsCa::NoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.not_before = now - CLOCK_SKEW;
        params.not_after = now + LEAF_VALIDITY;
        params.serial_number = Some(random_serial().map_err(AuthorityError::Serial)?);

        let leaf = params
            .signed_by(&self.leaf_key, &self.issuer)
            .map_err(leaf_error)?;
        let mut config = ServerConfig::builder_with_provider(Arc::clone(&self.provider))
            .with_safe_default_protocol_versions()
            .and_then(|builder| {
                builder.with_no_client_auth().with_single_cert(
                    vec![leaf.der().clone(), self.certificate.clone()],
                    self.leaf_key_der.clone_key(),
                )
            })
            .map_err(|source| AuthorityError::ServerConfig {
                host: host.to_owned(),
                source,
            })?;

        config.alpn_protocols = vec![HTTP1_ALPN.to_vec()];

        Ok(config)
    }
}

fn distinguished_name(common_name: &str) -> DistinguishedName {
    let mut name = DistinguishedName::new();

    name.push(DnType::CommonName, common_name);
    name.push(DnType::OrganizationName, "vibecord");
    name
}

fn write_private(path: &Path, contents: &[u8]) -> Result<(), AuthorityError> {
    let write_error = |source| AuthorityError::WriteKey {
        path: path.to_owned(),
        source,
    };

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(write_error)?;
    }

    let mut options = fs::OpenOptions::new();

    options.write(true).create_new(true);

    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);

    let mut file = options.open(path).map_err(write_error)?;
    file.write_all(contents).map_err(write_error)
}

#[cfg(test)]
mod tests {
    use rcgen::PublicKeyData;

    use super::*;

    #[test]
    fn issues_only_for_permitted_domains() {
        let authority =
            CertificateAuthority::ephemeral(vec!["discord.com".into(), "discord.gg".into()])
                .unwrap();

        assert!(authority.server_config("discord.com").is_ok());
        assert!(
            authority
                .server_config("gateway-us-east1-b.discord.gg")
                .is_ok()
        );
        assert!(matches!(
            authority.server_config("example.com"),
            Err(AuthorityError::HostNotPermitted { .. })
        ));
        assert!(matches!(
            authority.server_config("evildiscord.com"),
            Err(AuthorityError::HostNotPermitted { .. })
        ));
    }

    #[test]
    fn reuses_cached_configs() {
        let authority = CertificateAuthority::ephemeral(vec!["discord.com".into()]).unwrap();

        let first = authority.server_config("discord.com").unwrap();
        let second = authority.server_config("DISCORD.com").unwrap();

        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn persists_and_reloads_the_key() {
        let directory =
            std::env::temp_dir().join(format!("vibecord-authority-{}", std::process::id()));
        let key_path = directory.join("authority.key.pem");
        let _ = fs::remove_dir_all(&directory);

        let first =
            CertificateAuthority::load_or_create(&key_path, vec!["discord.com".into()]).unwrap();
        let second =
            CertificateAuthority::load_or_create(&key_path, vec!["discord.com".into()]).unwrap();

        assert_eq!(
            first.issuer.key().der_bytes(),
            second.issuer.key().der_bytes()
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            assert_eq!(
                fs::metadata(&key_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        fs::remove_dir_all(&directory).unwrap();
    }
}
