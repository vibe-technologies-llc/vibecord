use std::{path::PathBuf, time::Duration};

use vibecord_control::{Client, ClientError, Request, Response};

pub struct Line {
    socket: Option<PathBuf>,
    client: Option<Client>,
}

impl Line {
    pub fn new(socket: Option<PathBuf>) -> Self {
        Self {
            socket,
            client: None,
        }
    }

    fn connect(&self, timeout: Duration) -> Result<Client, ClientError> {
        #[cfg(unix)]
        match &self.socket {
            Some(path) => Client::connect(path, timeout),
            None => Client::from_env(timeout),
        }

        #[cfg(windows)]
        {
            let _ = &self.socket;
            Client::from_env(timeout)
        }
    }

    fn send_on(
        &mut self,
        mut client: Client,
        request: &Request,
        timeout: Duration,
    ) -> Result<Response, ClientError> {
        client.set_timeout(timeout)?;

        let answer = client.send(request)?;

        self.client = Some(client);

        Ok(answer)
    }

    pub fn send(&mut self, request: &Request, timeout: Duration) -> Result<Response, ClientError> {
        if let Some(kept) = self.client.take() {
            let answer = self.send_on(kept, request, timeout);

            if !matches!(&answer, Err(error) if error.is_before_delivery()) {
                return answer;
            }
        }

        let fresh = self.connect(timeout)?;

        self.send_on(fresh, request, timeout)
    }
}
