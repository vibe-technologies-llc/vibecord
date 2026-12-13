use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use vibecord_sync::{RandomError, challenge_of, random_token};

const LOGIN_LIFETIME: Duration = Duration::from_secs(10 * 60);
const CODE_LIFETIME: Duration = Duration::from_secs(2 * 60);
const MOST_WAITING: usize = 256;
const SHORTEST_STATE: usize = 16;
const LONGEST_STATE: usize = 128;
const CHALLENGE_LENGTH: usize = 43;
const LOWEST_PORT: u16 = 1024;

#[derive(Debug, thiserror::Error)]
pub enum LoginRefusal {
    #[error("the loopback port must be a number from {LOWEST_PORT} to 65535")]
    Port,
    #[error("the state must be {SHORTEST_STATE} to {LONGEST_STATE} letters, digits, `-` or `_`")]
    State,
    #[error("the challenge must be an S256 code challenge")]
    Challenge,
    #[error("too many logins are waiting; try again in a few minutes")]
    Busy,
    #[error(transparent)]
    Random(#[from] RandomError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub port: u16,
    pub state: String,
    challenge: String,
    expires: Instant,
}

struct Issued {
    user_id: String,
    challenge: String,
    expires: Instant,
}

#[derive(Default)]
pub struct Logins {
    pending: Mutex<HashMap<String, Pending>>,
    issued: Mutex<HashMap<String, Issued>>,
}

fn url_safe(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

impl Logins {
    pub fn start(
        &self,
        port: &str,
        state: &str,
        challenge: &str,
        now: Instant,
    ) -> Result<String, LoginRefusal> {
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|port| *port >= LOWEST_PORT)
            .ok_or(LoginRefusal::Port)?;

        if !(SHORTEST_STATE..=LONGEST_STATE).contains(&state.len()) || !url_safe(state) {
            return Err(LoginRefusal::State);
        }

        if challenge.len() != CHALLENGE_LENGTH || !url_safe(challenge) {
            return Err(LoginRefusal::Challenge);
        }

        let mut pending = self.pending.lock();

        pending.retain(|_, login| login.expires > now);

        if pending.len() >= MOST_WAITING {
            return Err(LoginRefusal::Busy);
        }

        let key = random_token()?;

        pending.insert(
            key.clone(),
            Pending {
                port,
                state: state.to_owned(),
                challenge: challenge.to_owned(),
                expires: now + LOGIN_LIFETIME,
            },
        );

        Ok(key)
    }

    pub fn resume(&self, key: &str, now: Instant) -> Option<Pending> {
        self.pending
            .lock()
            .remove(key)
            .filter(|login| login.expires > now)
    }

    pub fn issue(
        &self,
        login: &Pending,
        user_id: &str,
        now: Instant,
    ) -> Result<String, LoginRefusal> {
        let mut issued = self.issued.lock();

        issued.retain(|_, code| code.expires > now);

        if issued.len() >= MOST_WAITING {
            return Err(LoginRefusal::Busy);
        }

        let code = random_token()?;

        issued.insert(
            code.clone(),
            Issued {
                user_id: user_id.to_owned(),
                challenge: login.challenge.clone(),
                expires: now + CODE_LIFETIME,
            },
        );

        Ok(code)
    }

    pub fn redeem(&self, code: &str, verifier: &str, now: Instant) -> Option<String> {
        let issued = self.issued.lock().remove(code)?;

        (issued.expires > now && challenge_of(verifier) == issued.challenge)
            .then_some(issued.user_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    const STATE: &str = "client-state-0123456789";

    #[test]
    fn a_code_goes_only_to_the_holder_of_the_verifier_and_only_once() {
        let logins = Logins::default();
        let now = Instant::now();

        let key = logins.start("40001", STATE, CHALLENGE, now).unwrap();
        let login = logins.resume(&key, now).unwrap();
        let code = logins.issue(&login, "100", now).unwrap();
        let stolen = logins.issue(&login, "100", now).unwrap();

        assert_eq!((login.port, login.state.as_str()), (40001, STATE));
        assert_eq!(logins.resume(&key, now), None);
        assert_eq!(logins.redeem(&stolen, "a-guessed-verifier", now), None);
        assert_eq!(logins.redeem(&stolen, VERIFIER, now), None);
        assert_eq!(logins.redeem(&code, VERIFIER, now).as_deref(), Some("100"));
        assert_eq!(logins.redeem(&code, VERIFIER, now), None);
    }

    #[test]
    fn stale_logins_and_codes_lapse() {
        let logins = Logins::default();
        let now = Instant::now();

        let key = logins.start("40001", STATE, CHALLENGE, now).unwrap();
        let fresh = logins.start("40001", STATE, CHALLENGE, now).unwrap();
        let login = logins.resume(&fresh, now).unwrap();
        let code = logins.issue(&login, "100", now).unwrap();

        assert_eq!(logins.resume(&key, now + LOGIN_LIFETIME), None);
        assert_eq!(logins.redeem(&code, VERIFIER, now + CODE_LIFETIME), None);
    }

    #[test]
    fn malformed_starts_are_refused() {
        let logins = Logins::default();
        let now = Instant::now();

        assert!(matches!(
            logins.start("80", STATE, CHALLENGE, now),
            Err(LoginRefusal::Port)
        ));
        assert!(matches!(
            logins.start("40001", "short", CHALLENGE, now),
            Err(LoginRefusal::State)
        ));
        assert!(matches!(
            logins.start("40001", "bad state with spaces!", CHALLENGE, now),
            Err(LoginRefusal::State)
        ));
        assert!(matches!(
            logins.start("40001", STATE, "plain", now),
            Err(LoginRefusal::Challenge)
        ));
    }
}
