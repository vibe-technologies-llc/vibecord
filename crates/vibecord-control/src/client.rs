use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::Value;

use crate::protocol::{
    AboutView, MAX_RESPONSE, MenuEntry, PluginView, Request, Response, SOCKET_ENV, Saved,
};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("{SOCKET_ENV} is not set, so this process was not launched by vibecord")]
    NoSocket,
    #[error("connecting to the vibecord control socket {path} failed")]
    Connect {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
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
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    line: String,
}

impl Client {
    pub fn from_env(timeout: Duration) -> Result<Self, ClientError> {
        let path = std::env::var_os(SOCKET_ENV).ok_or(ClientError::NoSocket)?;

        Self::connect(Path::new(&path), timeout)
    }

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
