#[cfg(windows)]
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    time::Duration,
};
#[cfg(unix)]
use std::{
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
};

#[cfg(windows)]
use serde::Serialize;
use serde_json::Value;

use crate::protocol::{
    AboutView, MAX_RESPONSE, MenuEntry, PluginView, Request, Response, SOCKET_ENV, Saved,
};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("{SOCKET_ENV} is not set, so this process was not launched by vibecord")]
    NoSocket,
    #[cfg(unix)]
    #[error("connecting to the vibecord control socket {path} failed")]
    Connect {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[cfg(windows)]
    #[error("{SOCKET_ENV} does not name a valid local vibecord control endpoint")]
    InvalidEndpoint,
    #[cfg(windows)]
    #[error("connecting to the vibecord control endpoint at {address} failed")]
    Connect {
        address: SocketAddr,
        #[source]
        source: io::Error,
    },
    #[cfg(windows)]
    #[error("authorizing with the vibecord control endpoint failed")]
    Authorize(#[source] io::Error),
    #[error("setting the control socket timeout failed")]
    Timeout(#[source] io::Error),
    #[error("encoding a control request failed")]
    Encode(#[source] serde_json::Error),
    #[error("sending a control request failed")]
    Write(#[source] io::Error),
    #[error("reading a control response failed")]
    Read(#[source] io::Error),
    #[error("the control socket closed before answering")]
    Closed,
    #[error("a control response is longer than {limit} bytes")]
    ResponseTooLong { limit: usize },
    #[error("a control response is not valid")]
    Decode(#[source] serde_json::Error),
    #[error("the control socket answered a {request} request with {response}")]
    UnexpectedResponse {
        request: &'static str,
        response: &'static str,
    },
}

impl ClientError {
    pub fn is_before_delivery(&self) -> bool {
        matches!(self, Self::Write(error) if error.kind() == io::ErrorKind::BrokenPipe)
    }
}

pub struct Client {
    reader: BufReader<Stream>,
    writer: Stream,
    line: String,
}

#[cfg(unix)]
type Stream = UnixStream;
#[cfg(windows)]
type Stream = TcpStream;

impl Client {
    #[cfg(unix)]
    pub fn from_env(timeout: Duration) -> Result<Self, ClientError> {
        let path = std::env::var_os(SOCKET_ENV).ok_or(ClientError::NoSocket)?;

        Self::connect(Path::new(&path), timeout)
    }

    #[cfg(unix)]
    pub fn connect(path: &Path, timeout: Duration) -> Result<Self, ClientError> {
        let stream = UnixStream::connect(path).map_err(|source| ClientError::Connect {
            path: path.to_owned(),
            source,
        })?;

        let writer = stream.try_clone().map_err(ClientError::Timeout)?;

        let client = Self {
            reader: BufReader::new(stream),
            writer,
            line: String::new(),
        };

        client.set_timeout(timeout)?;

        Ok(client)
    }

    #[cfg(windows)]
    pub fn from_env(timeout: Duration) -> Result<Self, ClientError> {
        let endpoint = match std::env::var(SOCKET_ENV) {
            Ok(endpoint) => endpoint,
            Err(std::env::VarError::NotPresent) => return Err(ClientError::NoSocket),
            Err(std::env::VarError::NotUnicode(_)) => return Err(ClientError::InvalidEndpoint),
        };

        Self::connect(&endpoint, timeout)
    }

    #[cfg(windows)]
    pub fn connect(endpoint: &str, timeout: Duration) -> Result<Self, ClientError> {
        let Endpoint { address, token } = Endpoint::parse(endpoint)?;
        let timeout = timeout.max(Duration::from_millis(1));

        let mut stream = TcpStream::connect_timeout(&address, timeout)
            .map_err(|source| ClientError::Connect { address, source })?;

        stream
            .set_read_timeout(Some(timeout))
            .and_then(|()| stream.set_write_timeout(Some(timeout)))
            .and_then(|()| stream.set_nodelay(true))
            .map_err(ClientError::Timeout)?;

        let mut authorization =
            serde_json::to_vec(&Authorization { token: &token }).map_err(ClientError::Encode)?;

        authorization.push(b'\n');
        stream
            .write_all(&authorization)
            .map_err(ClientError::Authorize)?;

        let writer = stream.try_clone().map_err(ClientError::Timeout)?;

        Ok(Self {
            reader: BufReader::new(stream),
            writer,
            line: String::new(),
        })
    }

    pub fn set_timeout(&self, timeout: Duration) -> Result<(), ClientError> {
        self.writer
            .set_read_timeout(Some(timeout))
            .and_then(|()| self.writer.set_write_timeout(Some(timeout)))
            .map_err(ClientError::Timeout)
    }

    pub fn send(&mut self, request: &Request) -> Result<Response, ClientError> {
        let mut encoded = serde_json::to_vec(request).map_err(ClientError::Encode)?;

        encoded.push(b'\n');
        self.writer
            .write_all(&encoded)
            .map_err(ClientError::Write)?;

        self.line.clear();

        let read = (&mut self.reader)
            .take(MAX_RESPONSE as u64 + 1)
            .read_line(&mut self.line)
            .map_err(ClientError::Read)?;

        if read == 0 {
            return Err(ClientError::Closed);
        }

        if !self.line.ends_with('\n') {
            return Err(if read > MAX_RESPONSE {
                ClientError::ResponseTooLong {
                    limit: MAX_RESPONSE,
                }
            } else {
                ClientError::Closed
            });
        }

        serde_json::from_str(&self.line).map_err(ClientError::Decode)
    }

    pub fn plugins(&mut self) -> Result<Vec<PluginView>, ClientError> {
        match self.send(&Request::List)? {
            Response::Plugins { plugins } => Ok(plugins),
            other => Err(ClientError::UnexpectedResponse {
                request: "list",
                response: other.name(),
            }),
        }
    }

    pub fn open_link(&mut self, url: &str) -> Result<String, ClientError> {
        let request = Request::OpenLink {
            url: url.to_owned(),
        };

        match self.send(&request)? {
            Response::Link { url } => Ok(url),
            other => Err(ClientError::UnexpectedResponse {
                request: "open_link",
                response: other.name(),
            }),
        }
    }
}

#[cfg(windows)]
const TCP_PREFIX: &str = "tcp://";
#[cfg(windows)]
const TOKEN_HEX_LEN: usize = 64;

#[cfg(windows)]
struct Endpoint {
    address: SocketAddr,
    token: String,
}

#[cfg(windows)]
impl Endpoint {
    fn parse(endpoint: &str) -> Result<Self, ClientError> {
        let (address, token) = endpoint
            .strip_prefix(TCP_PREFIX)
            .and_then(|endpoint| endpoint.rsplit_once('/'))
            .ok_or(ClientError::InvalidEndpoint)?;
        let address: SocketAddr = address.parse().map_err(|_| ClientError::InvalidEndpoint)?;
        let local =
            matches!(address, SocketAddr::V4(address) if *address.ip() == Ipv4Addr::LOCALHOST);
        let token_is_valid =
            token.len() == TOKEN_HEX_LEN && token.as_bytes().iter().all(u8::is_ascii_hexdigit);

        if !local || !token_is_valid {
            return Err(ClientError::InvalidEndpoint);
        }

        Ok(Self {
            address,
            token: token.to_owned(),
        })
    }
}

#[cfg(windows)]
#[derive(Serialize)]
struct Authorization<'a> {
    token: &'a str,
}

impl Client {
    pub fn about(&mut self) -> Result<AboutView, ClientError> {
        match self.send(&Request::About)? {
            Response::About { about } => Ok(about),
            other => Err(ClientError::UnexpectedResponse {
                request: "about",
                response: other.name(),
            }),
        }
    }

    pub fn query(&mut self, plugin: &str, question: &str) -> Result<Value, ClientError> {
        let request = Request::Query {
            plugin: plugin.to_owned(),
            question: question.to_owned(),
        };

        match self.send(&request)? {
            Response::Answer { answer } => Ok(answer),
            other => Err(ClientError::UnexpectedResponse {
                request: "query",
                response: other.name(),
            }),
        }
    }

    pub fn act(&mut self, plugin: &str, action: &str) -> Result<Value, ClientError> {
        let request = Request::Act {
            plugin: plugin.to_owned(),
            action: action.to_owned(),
        };

        match self.send(&request)? {
            Response::Answer { answer } => Ok(answer),
            other => Err(ClientError::UnexpectedResponse {
                request: "act",
                response: other.name(),
            }),
        }
    }

    pub fn control(
        &mut self,
        plugin: &str,
        control: &str,
        input: Value,
    ) -> Result<Value, ClientError> {
        let request = Request::Control {
            plugin: plugin.to_owned(),
            control: control.to_owned(),
            input,
        };

        match self.send(&request)? {
            Response::Answer { answer } => Ok(answer),
            other => Err(ClientError::UnexpectedResponse {
                request: "control",
                response: other.name(),
            }),
        }
    }

    pub fn menu_entries(&mut self, message: u64) -> Result<Vec<MenuEntry>, ClientError> {
        match self.send(&Request::MenuEntries { message })? {
            Response::Entries { entries } => Ok(entries),
            other => Err(ClientError::UnexpectedResponse {
                request: "menu_entries",
                response: other.name(),
            }),
        }
    }

    pub fn run_message_command(&mut self, request: Request) -> Result<(), ClientError> {
        match self.send(&request)? {
            Response::Started => Ok(()),
            other => Err(ClientError::UnexpectedResponse {
                request: "run_message_command",
                response: other.name(),
            }),
        }
    }

    pub fn set_automatic_updates(
        &mut self,
        enabled: bool,
    ) -> Result<(AboutView, Saved), ClientError> {
        match self.send(&Request::SetAutomaticUpdates { enabled })? {
            Response::UpdatesSet { about, saved } => Ok((about, saved)),
            other => Err(ClientError::UnexpectedResponse {
                request: "set_automatic_updates",
                response: other.name(),
            }),
        }
    }

    pub fn update(&mut self) -> Result<AboutView, ClientError> {
        match self.send(&Request::Update)? {
            Response::About { about } => Ok(about),
            other => Err(ClientError::UnexpectedResponse {
                request: "update",
                response: other.name(),
            }),
        }
    }

    pub fn set_inject(&mut self, enabled: bool) -> Result<(AboutView, Saved), ClientError> {
        match self.send(&Request::SetInject { enabled })? {
            Response::Injected { about, saved } => Ok((about, saved)),
            other => Err(ClientError::UnexpectedResponse {
                request: "set_inject",
                response: other.name(),
            }),
        }
    }
}

impl Response {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Plugins { .. } => "plugins",
            Self::Changed { .. } => "changed",
            Self::Link { .. } => "link",
            Self::About { .. } => "about",
            Self::Injected { .. } => "injected",
            Self::UpdatesSet { .. } => "updates_set",
            Self::Answer { .. } => "answer",
            Self::Entries { .. } => "entries",
            Self::Started => "started",
            Self::Refused { .. } => "refused",
        }
    }
}
