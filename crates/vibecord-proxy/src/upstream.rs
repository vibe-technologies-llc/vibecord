use std::{net::SocketAddr, sync::Arc};

use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use tokio::net::{TcpStream, lookup_host};
use tokio_rustls::{TlsConnector, client::TlsStream};

use crate::ProxyError;

const HTTPS_PORT: u16 = 443;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolver {
    System,
    Fixed(SocketAddr),
}

pub struct Upstream {
    connector: TlsConnector,
    resolver: Resolver,
}

impl Upstream {
    pub fn new(roots: RootCertStore, resolver: Resolver) -> Self {
        let mut config = ClientConfig::builder_with_provider(crate::crypto::provider())
            .with_safe_default_protocol_versions()
            .expect("the ring provider supports the default protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();

        config.alpn_protocols = vec![b"http/1.1".to_vec()];

        Self {
            connector: TlsConnector::from(Arc::new(config)),
            resolver,
        }
    }

    pub fn public(resolver: Resolver) -> Self {
        Self::new(
            RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
            resolver,
        )
    }

    async fn address(&self, host: &str, port: u16) -> Result<SocketAddr, ProxyError> {
        match self.resolver {
            Resolver::Fixed(address) => Ok(address),
            Resolver::System => lookup_host((host, port))
                .await
                .map_err(|source| ProxyError::Resolve {
                    host: host.to_owned(),
                    source,
                })?
                .next()
                .ok_or_else(|| ProxyError::NoAddress {
                    host: host.to_owned(),
                }),
        }
    }

    pub(crate) async fn tunnel(&self, host: &str, port: u16) -> Result<TcpStream, ProxyError> {
        let address = self.address(host, port).await?;

        TcpStream::connect(address)
            .await
            .map_err(|source| ProxyError::UpstreamConnect {
                host: host.to_owned(),
                source,
            })
    }

    pub async fn connect(&self, host: &str) -> Result<TlsStream<TcpStream>, ProxyError> {
        self.connect_to(host, HTTPS_PORT).await
    }

    pub async fn connect_to(
        &self,
        host: &str,
        port: u16,
    ) -> Result<TlsStream<TcpStream>, ProxyError> {
        let connect_error = |source| ProxyError::UpstreamConnect {
            host: host.to_owned(),
            source,
        };

        let name =
            ServerName::try_from(host.to_owned()).map_err(|_| ProxyError::InvalidServerName {
                host: host.to_owned(),
            })?;

        let tcp = self.tunnel(host, port).await?;

        tcp.set_nodelay(true).map_err(connect_error)?;

        self.connector
            .connect(name, tcp)
            .await
            .map_err(connect_error)
    }
}
