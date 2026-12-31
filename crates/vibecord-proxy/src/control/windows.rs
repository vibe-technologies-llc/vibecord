use std::{
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener as StdListener},
    sync::Arc,
    time::Duration,
};

use serde::Deserialize;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use tracing::{debug, info};
use vibecord_control::{MAX_LINE, Refusal, Request, Response};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};

use super::{About, Control, Updates};
use crate::Shared;

const TOKEN_BYTES: usize = 32;
const AUTHORIZATION_LIMIT: usize = 128;
const AUTHORIZATION_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum ControlSocketError {
    #[error("binding the local Windows control endpoint failed")]
    Bind(#[source] io::Error),
    #[error("reading the local Windows control endpoint address failed")]
    LocalAddress(#[source] io::Error),
    #[error("the Windows system random generator failed with NTSTATUS {status:#x}")]
    Random { status: i32 },
    #[error("accepting a control connection failed")]
    Accept(#[source] io::Error),
}

pub struct ControlServer {
    listener: TcpListener,
    address: SocketAddr,
    endpoint: String,
    token: String,
    state: Arc<Control>,
}

impl ControlServer {
    pub(crate) fn bind(
        shared: Arc<Shared>,
        about: About,
        updates: Arc<dyn Updates>,
    ) -> Result<Self, ControlSocketError> {
        let listener = StdListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
            .map_err(ControlSocketError::Bind)?;

        listener
            .set_nonblocking(true)
            .map_err(ControlSocketError::Bind)?;

        let address = listener
            .local_addr()
            .map_err(ControlSocketError::LocalAddress)?;
        let listener = TcpListener::from_std(listener).map_err(ControlSocketError::Bind)?;
        let token = random_token()?;
        let endpoint = format!("tcp://{address}/{token}");

        Ok(Self {
            listener,
            address,
            endpoint,
            token,
            state: Arc::new(Control::new(shared, about, updates)),
        })
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub async fn run(self) -> Result<(), ControlSocketError> {
        info!(address = %self.address, "Windows control endpoint listening");

        loop {
            let (stream, peer) = self
                .listener
                .accept()
                .await
                .map_err(ControlSocketError::Accept)?;

            if !peer.ip().is_loopback() {
                debug!(%peer, "refused a non-local control connection");
                continue;
            }

            let state = Arc::clone(&self.state);
            let token = self.token.clone();
            let _ = stream.set_nodelay(true);

            tokio::spawn(async move {
                if let Err(error) = serve(stream, &state, &token).await {
                    debug!(%peer, %error, "control connection ended with an error");
                }
            });
        }
    }
}

fn random_token() -> Result<String, ControlSocketError> {
    let mut bytes = [0_u8; TOKEN_BYTES];

    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };

    if status < 0 {
        return Err(ControlSocketError::Random { status });
    }

    const HEX: &[u8; 16] = b"0123456789abcdef";

    let mut token = String::with_capacity(TOKEN_BYTES * 2);

    for byte in bytes {
        token.push(HEX[usize::from(byte >> 4)] as char);
        token.push(HEX[usize::from(byte & 0x0f)] as char);
    }

    Ok(token)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Authorization {
    token: String,
}

fn same_token(found: &str, expected: &str) -> bool {
    if found.len() != expected.len() {
        return false;
    }

    found
        .as_bytes()
        .iter()
        .zip(expected.as_bytes())
        .fold(0_u8, |different, (left, right)| different | (left ^ right))
        == 0
}

async fn authorize<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    expected: &str,
) -> io::Result<bool> {
    let mut line = String::new();

    let read = (&mut *reader)
        .take(AUTHORIZATION_LIMIT as u64 + 1)
        .read_line(&mut line)
        .await?;

    if read == 0 || !line.ends_with('\n') || read > AUTHORIZATION_LIMIT {
        return Ok(false);
    }

    Ok(serde_json::from_str::<Authorization>(&line)
        .is_ok_and(|authorization| same_token(&authorization.token, expected)))
}

async fn serve(stream: TcpStream, state: &Control, token: &str) -> io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    let authorized = tokio::time::timeout(AUTHORIZATION_TIMEOUT, authorize(&mut reader, token))
        .await
        .unwrap_or(Ok(false))?;

    if !authorized {
        return Ok(());
    }

    let mut line = String::new();

    loop {
        line.clear();

        let read = (&mut reader)
            .take(MAX_LINE as u64 + 1)
            .read_line(&mut line)
            .await?;

        if read == 0 {
            return Ok(());
        }

        let too_long = !line.ends_with('\n') && read > MAX_LINE;

        let response = if too_long {
            Response::Refused {
                refusal: Refusal::RequestTooLong { limit: MAX_LINE },
            }
        } else {
            match serde_json::from_str::<Request>(&line) {
                Ok(request) => state.request(request),
                Err(error) => Response::Refused {
                    refusal: Refusal::MalformedRequest {
                        detail: error.to_string(),
                    },
                },
            }
        };

        let mut encoded = serde_json::to_vec(&response).map_err(io::Error::other)?;

        encoded.push(b'\n');
        writer.write_all(&encoded).await?;

        if too_long {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_full_width_hex_from_the_system_generator() {
        let first = random_token().unwrap();
        let second = random_token().unwrap();

        assert_eq!(first.len(), TOKEN_BYTES * 2);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }

    #[test]
    fn token_comparison_checks_every_byte() {
        let token = "a".repeat(TOKEN_BYTES * 2);
        let mut changed = token.clone();

        changed.replace_range(changed.len() - 1.., "b");

        assert!(same_token(&token, &token));
        assert!(!same_token(&changed, &token));
        assert!(!same_token(&token[..token.len() - 1], &token));
    }

    #[tokio::test]
    async fn only_the_exact_json_authorization_is_accepted() {
        let token = "ab".repeat(TOKEN_BYTES);

        for (line, accepted) in [
            (format!("{{\"token\":\"{token}\"}}\n"), true),
            (
                format!("{{\"token\":\"{}\"}}\n", "cd".repeat(TOKEN_BYTES)),
                false,
            ),
            (format!("{{\"token\":\"{token}\",\"extra\":true}}\n"), false),
            (format!(r#"{{"token":"{token}"}}"#), false),
        ] {
            let (mut client, mut server) = tokio::io::duplex(256);

            client.write_all(line.as_bytes()).await.unwrap();
            drop(client);

            let mut server = BufReader::new(&mut server);

            assert_eq!(authorize(&mut server, &token).await.unwrap(), accepted);
        }
    }

    #[tokio::test]
    async fn authorization_keeps_a_request_read_in_the_same_packet() {
        let token = "ab".repeat(TOKEN_BYTES);
        let authorization = format!("{{\"token\":\"{token}\"}}\n");
        let request = serde_json::to_string(&Request::List).unwrap();
        let (mut client, server) = tokio::io::duplex(256);

        client
            .write_all(format!("{authorization}{request}\n").as_bytes())
            .await
            .unwrap();
        drop(client);

        let mut server = BufReader::new(server);

        assert!(authorize(&mut server, &token).await.unwrap());

        let mut line = String::new();

        server.read_line(&mut line).await.unwrap();

        assert!(matches!(
            serde_json::from_str::<Request>(&line),
            Ok(Request::List)
        ));
    }
}
