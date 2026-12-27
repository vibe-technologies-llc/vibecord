use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};
use tracing::{debug, info};
use vibecord_control::{MAX_LINE, Refusal, Request, Response};

use super::{About, Control, Updates};
use crate::Shared;

const DIRECTORY_MODE: u32 = 0o700;
const SOCKET_MODE: u32 = 0o600;

#[derive(Debug, thiserror::Error)]
pub enum ControlSocketError {
    #[error("creating the control socket directory {path} failed")]
    Directory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} exists and is not a socket, so it was left alone")]
    NotASocket { path: PathBuf },
    #[error("removing the stale control socket {path} failed")]
    RemoveStale {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("binding the control socket {path} failed")]
    Bind {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("restricting the control socket {path} to its owner failed")]
    Permissions {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("accepting a control connection failed")]
    Accept(#[source] io::Error),
}

pub struct ControlServer {
    listener: UnixListener,
    path: PathBuf,
    state: Arc<Control>,
}

impl ControlServer {
    pub(crate) fn bind(
        path: &Path,
        shared: Arc<Shared>,
        about: About,
        updates: Arc<dyn Updates>,
    ) -> Result<Self, ControlSocketError> {
        if let Some(directory) = path.parent() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(DIRECTORY_MODE)
                .create(directory)
                .map_err(|source| ControlSocketError::Directory {
                    path: directory.to_owned(),
                    source,
                })?;
        }

        remove_stale(path)?;

        let listener = UnixListener::bind(path).map_err(|source| ControlSocketError::Bind {
            path: path.to_owned(),
            source,
        })?;

        fs::set_permissions(path, fs::Permissions::from_mode(SOCKET_MODE)).map_err(|source| {
            ControlSocketError::Permissions {
                path: path.to_owned(),
                source,
            }
        })?;

        Ok(Self {
            listener,
            path: path.to_owned(),
            state: Arc::new(Control::new(shared, about, updates)),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub async fn run(self) -> Result<(), ControlSocketError> {
        info!(path = %self.path.display(), "control socket listening");

        loop {
            let (stream, _) = self
                .listener
                .accept()
                .await
                .map_err(ControlSocketError::Accept)?;
            let state = Arc::clone(&self.state);

            tokio::spawn(async move {
                if let Err(error) = serve(stream, &state).await {
                    debug!(%error, "control connection ended with an error");
                }
            });
        }
    }
}

fn remove_stale(path: &Path) -> Result<(), ControlSocketError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            fs::remove_file(path).map_err(|source| ControlSocketError::RemoveStale {
                path: path.to_owned(),
                source,
            })
        }

        Ok(_) => Err(ControlSocketError::NotASocket {
            path: path.to_owned(),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ControlSocketError::RemoveStale {
            path: path.to_owned(),
            source,
        }),
    }
}

async fn serve(stream: UnixStream, state: &Control) -> io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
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
