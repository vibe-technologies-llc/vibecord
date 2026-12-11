use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    time::Duration,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPTED: &str = "ok";
const TOKEN_LENGTH: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum HandOffError {
    #[error("reading Phoenix's hand-off file {path} failed")]
    PortFileUnreadable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(
        "Phoenix's hand-off file {path} holds {contents:?}, not `<port> <{TOKEN_LENGTH} hex digit token>`"
    )]
    PortFileMalformed { path: PathBuf, contents: String },
    #[error("connecting to Phoenix's hand-off listener on port {port} failed")]
    Connect {
        port: u16,
        #[source]
        source: io::Error,
    },
    #[error("sending the launch to Phoenix failed")]
    Send(#[source] io::Error),
    #[error("reading Phoenix's answer to the hand-off failed")]
    Receive(#[source] io::Error),
    #[error("the running Phoenix refused the hand-off, answering {answer:?}")]
    Refused { answer: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listener {
    pub port: u16,
    pub token: String,
}

impl Listener {
    pub fn parse(contents: &str) -> Option<Self> {
        let (port, token) = contents.trim_end().split_once(' ')?;
        let port = port.parse().ok()?;
        let is_token =
            token.len() == TOKEN_LENGTH && token.bytes().all(|byte| byte.is_ascii_hexdigit());

        is_token.then(|| Self {
            port,
            token: token.to_owned(),
        })
    }

    pub fn read(path: &Path) -> Result<Self, HandOffError> {
        let contents =
            fs::read_to_string(path).map_err(|source| HandOffError::PortFileUnreadable {
                path: path.to_owned(),
                source,
            })?;

        Self::parse(&contents).ok_or_else(|| HandOffError::PortFileMalformed {
            path: path.to_owned(),
            contents,
        })
    }

    pub fn request(&self, args: &[String]) -> Vec<u8> {
        let mut request = format!("{}\n", self.token).into_bytes();

        request.extend(serde_json::to_vec(args).unwrap_or_else(|_| b"[]".to_vec()));
        request.push(b'\n');
        request
    }

    pub fn send(&self, args: &[String]) -> Result<(), HandOffError> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let mut stream =
            TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).map_err(|source| {
                HandOffError::Connect {
                    port: self.port,
                    source,
                }
            })?;

        stream
            .set_read_timeout(Some(ANSWER_TIMEOUT))
            .and_then(|()| stream.set_write_timeout(Some(ANSWER_TIMEOUT)))
            .and_then(|()| stream.write_all(&self.request(args)))
            .and_then(|()| stream.flush())
            .map_err(HandOffError::Send)?;

        let mut answer = String::new();

        BufReader::new(stream)
            .read_line(&mut answer)
            .map_err(HandOffError::Receive)?;

        match answer.trim_end() {
            ACCEPTED => Ok(()),
            refused => Err(HandOffError::Refused {
                answer: refused.to_owned(),
            }),
        }
    }
}

pub fn hand_off(port_file: &Path, args: &[String]) -> Result<(), HandOffError> {
    Listener::read(port_file)?.send(args)
}

#[cfg(test)]
mod tests {
    use std::{io::Read, net::TcpListener, thread};

    use super::*;

    const TOKEN: &str = "2b44acaca340d915cfae8293b26a578a";

    fn listener_answering(answer: &'static str) -> (Listener, thread::JoinHandle<Vec<u8>>) {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = socket.local_addr().unwrap().port();

        let server = thread::spawn(move || {
            let (mut stream, _) = socket.accept().unwrap();
            let mut received = Vec::new();
            let mut byte = [0];

            while received.iter().filter(|&&b| b == b'\n').count() < 2 {
                stream.read_exact(&mut byte).unwrap();
                received.push(byte[0]);
            }

            stream.write_all(answer.as_bytes()).unwrap();
            received
        });

        let listener = Listener {
            port,
            token: TOKEN.into(),
        };

        (listener, server)
    }

    #[test]
    fn parses_the_port_file_phoenix_writes() {
        assert_eq!(
            Listener::parse(&format!("34627 {TOKEN}\n")),
            Some(Listener {
                port: 34627,
                token: TOKEN.into()
            })
        );

        assert_eq!(Listener::parse(""), None);
        assert_eq!(Listener::parse("34627"), None);
        assert_eq!(Listener::parse(&format!("port {TOKEN}")), None);
        assert_eq!(Listener::parse("34627 short"), None);
        assert_eq!(Listener::parse(&format!("70000 {TOKEN}")), None);
    }

    #[test]
    fn sends_the_token_then_the_arguments_as_phoenix_does() {
        let listener = Listener {
            port: 34627,
            token: TOKEN.into(),
        };

        assert_eq!(
            listener.request(&["discord://-/channels/@me".into()]),
            format!("{TOKEN}\n[\"discord://-/channels/@me\"]\n").into_bytes()
        );
        assert_eq!(listener.request(&[]), format!("{TOKEN}\n[]\n").into_bytes());
    }

    #[test]
    fn an_ok_answer_takes_the_launch() {
        let (listener, server) = listener_answering("ok\n");

        let sent = listener.send(&["discord://-/channels/@me".into()]);
        let received = server.join().unwrap();

        assert!(sent.is_ok());
        assert_eq!(
            received,
            format!("{TOKEN}\n[\"discord://-/channels/@me\"]\n").into_bytes()
        );
    }

    #[test]
    fn any_other_answer_is_a_refusal() {
        let (listener, server) = listener_answering("bad token\n");

        let sent = listener.send(&[]);

        server.join().unwrap();

        assert!(matches!(
            sent,
            Err(HandOffError::Refused { answer }) if answer == "bad token"
        ));
    }

    #[test]
    fn a_missing_port_file_names_its_path() {
        let path =
            std::env::temp_dir().join(format!("vibecord-no-app-port-{}", std::process::id()));

        assert!(matches!(
            hand_off(&path, &[]),
            Err(HandOffError::PortFileUnreadable { path: reported, .. }) if reported == path
        ));
    }
}
