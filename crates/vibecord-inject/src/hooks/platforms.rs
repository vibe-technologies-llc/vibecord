use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};

use parking_lot::{Mutex, RwLock};
use serde_json::Value;
use tracing::warn;
use vibecord_control::{Client, ClientError, known::platform_indicators};

use super::{
    frames::refresh_main_window_after_frame,
    main_thread::{self, Job},
};

pub const PLATFORM_COUNT: usize = 4;
pub const STATUS_COUNT: usize = 3;

const FIXED_COLOURS: [u32; STATUS_COUNT] = [0x23a5_5aff, 0xf0b2_32ff, 0xf23f_43ff];
const STATUS_BITS: u32 = 2;
const STATUS_MASK: u8 = 0b11;
const FRESH_FOR: Duration = Duration::from_millis(100);
const PENDING_GAP: Duration = Duration::from_millis(20);
const FAILED_PAUSE: Duration = Duration::from_secs(1);
const ASK_AGAIN_AFTER: Duration = Duration::from_millis(100);
const CONTROL_TIMEOUT: Duration = Duration::from_millis(50);
const REFRESH_THREAD: &str = "vibecord-platforms";
const OWNERS_KEPT: usize = 50_000;
const ASK_AT_MOST: usize = 100;
const DRAWN_KEPT: usize = 2_000;
const WATCH_EVERY: Duration = Duration::from_millis(500);
const WATCH_THREAD: &str = "vibecord-chat-icons";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    MemberList = 0,
    Messages = 1,
    FriendsPage = 2,
    ActiveNow = 3,
    DmList = 4,
    Profiles = 5,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Platforms {
    epoch: u64,
    version: u64,
    places: u8,
    users: HashMap<u64, u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    User(u64),
    Unknown(Instant),
}

#[derive(Default)]
struct Known {
    platforms: Platforms,
    owners: HashMap<u64, Owner>,
    pending: Vec<u64>,
    fetched: Option<Instant>,
    failed: bool,
    drawn_in_chat: HashMap<u64, u8>,
    chat_outdated: bool,
}

static KNOWN: RwLock<Option<Known>> = RwLock::new(None);
static REFRESHING: AtomicBool = AtomicBool::new(false);
static WATCHING: AtomicBool = AtomicBool::new(false);
static CLIENT: Mutex<Option<Client>> = Mutex::new(None);
static COLOURS: [AtomicU32; STATUS_COUNT] = [const { AtomicU32::new(0) }; STATUS_COUNT];

impl Known {
    fn shown_for(&self, message: u64) -> u8 {
        match self.owners.get(&message) {
            Some(Owner::User(user)) => self.platforms.users.get(user).copied().unwrap_or_default(),
            _ => 0,
        }
    }

    fn drawn_without_an_owner(&self, now: Instant) -> impl Iterator<Item = u64> + '_ {
        self.drawn_in_chat
            .keys()
            .copied()
            .filter(move |message| match self.owners.get(message) {
                Some(Owner::User(_)) => false,
                Some(Owner::Unknown(asked)) => now.duration_since(*asked) >= ASK_AGAIN_AFTER,
                None => true,
            })
    }

    fn take_question(&mut self, now: Instant) -> Vec<u64> {
        let take = self.pending.len().min(ASK_AT_MOST);
        let mut asked: Vec<u64> = self.pending.drain(..take).collect();

        let again: Vec<u64> = self
            .drawn_without_an_owner(now)
            .filter(|message| !asked.contains(message))
            .take(ASK_AT_MOST - asked.len())
            .collect();

        asked.extend(again);

        asked
    }

    fn catch_up_with_chat(&mut self) -> bool {
        let shown: Vec<(u64, u8)> = self
            .drawn_in_chat
            .keys()
            .map(|message| (*message, self.shown_for(*message)))
            .collect();

        let mut outdated = false;

        for (message, platforms) in shown {
            if let Some(drawn) = self.drawn_in_chat.get_mut(&message)
                && *drawn != platforms
            {
                *drawn = platforms;
                outdated = true;
            }
        }

        outdated
    }
}

impl Platforms {
    pub fn apply(&mut self, answer: &Value) {
        let Some(epoch) = answer.get("epoch").and_then(Value::as_u64) else {
            *self = Self::default();

            return;
        };

        if epoch != self.epoch {
            self.users.clear();
        }

        for (user, platforms) in pairs(answer, "users") {
            match u8::try_from(platforms) {
                Ok(0) | Err(_) => self.users.remove(&user),
                Ok(platforms) => self.users.insert(user, platforms),
            };
        }

        self.epoch = epoch;
        self.places = answer
            .get("places")
            .and_then(Value::as_u64)
            .and_then(|places| u8::try_from(places).ok())
            .unwrap_or_default();
        self.version = answer
            .get("version")
            .and_then(Value::as_u64)
            .unwrap_or_default();
    }

    pub fn shows(&self, place: Place) -> bool {
        self.places & 1 << place as u8 != 0
    }

    pub fn question(&self, asked: &[u64]) -> String {
        let mut question = format!(
            "{} {} {}",
            platform_indicators::PLATFORMS,
            self.epoch,
            self.version
        );

        for id in asked {
            question.push(' ');
            question.push_str(&id.to_string());
        }

        question
    }
}

fn pairs<'a>(answer: &'a Value, key: &str) -> impl Iterator<Item = (u64, u64)> + 'a {
    answer
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|pair| Some((pair.get(0)?.as_u64()?, pair.get(1)?.as_u64()?)))
}

pub fn apply_owners(owners: &mut HashMap<u64, Owner>, asked: &[u64], answer: &Value, now: Instant) {
    if owners.len() > OWNERS_KEPT {
        owners.clear();
    }

    let answered: HashMap<u64, u64> = pairs(answer, "owners").collect();

    for id in asked {
        let owner = answered
            .get(id)
            .map_or(Owner::Unknown(now), |user| Owner::User(*user));

        owners.insert(*id, owner);
    }
}

fn ask(client: &mut Option<Client>, question: &str) -> Result<Value, ClientError> {
    let connected = match client.take() {
        Some(connected) => connected,
        None => Client::from_env(CONTROL_TIMEOUT)?,
    };

    let connected = client.insert(connected);
    let answer = connected.query(platform_indicators::ID, question);

    if answer.is_err() {
        *client = None;
    }

    answer
}

fn refresh(client: &mut Option<Client>) {
    let (question, asked) = {
        let mut known = KNOWN.write();

        let known = known.get_or_insert_with(Known::default);

        let asked = known.take_question(Instant::now());

        (known.platforms.question(&asked), asked)
    };

    let answer = ask(client, &question);

    let mut known = KNOWN.write();

    let known = known.get_or_insert_with(Known::default);

    match &answer {
        Ok(answer) => {
            known.platforms.apply(answer);
            apply_owners(&mut known.owners, &asked, answer, Instant::now());

            if known.catch_up_with_chat() {
                known.chat_outdated = true;
            }
        }

        Err(error) => {
            if !known.failed {
                warn!(%error, "asking Platform Indicators for people's platforms failed");
            }

            known.pending.extend(asked);
        }
    }

    known.failed = answer.is_err();
    known.fetched = Some(Instant::now());
}

fn due() -> bool {
    let known = KNOWN.read();
    let Some(known) = known.as_ref() else {
        return true;
    };
    let Some(fetched) = known.fetched else {
        return true;
    };

    let since = fetched.elapsed();

    if known.failed {
        return since >= FAILED_PAUSE;
    }

    since >= FRESH_FOR || !known.pending.is_empty() && since >= PENDING_GAP
}

fn refresh_if_due() {
    if due()
        && let Some(mut client) = CLIENT.try_lock()
    {
        refresh(&mut client);
    }

    let flagged = KNOWN
        .read()
        .as_ref()
        .is_some_and(|known| known.chat_outdated);

    if flagged
        && KNOWN
            .write()
            .as_mut()
            .is_some_and(|known| std::mem::take(&mut known.chat_outdated))
    {
        refresh_main_window_after_frame();
    }
}

fn chat_needs_watching() -> bool {
    KNOWN.read().as_ref().is_some_and(|known| {
        known.platforms.shows(Place::Messages) && !known.drawn_in_chat.is_empty()
    })
}

fn watch_chat() {
    loop {
        thread::sleep(WATCH_EVERY);

        if !main_thread::available() || !chat_needs_watching() || !due() {
            continue;
        }

        refresh(&mut CLIENT.lock());

        let outdated = KNOWN
            .write()
            .as_mut()
            .is_some_and(|known| std::mem::take(&mut known.chat_outdated));

        if outdated {
            main_thread::run_on_main_thread(Job::RefreshMainWindow);
        }
    }
}

pub fn watch_chat_in_background() {
    if WATCHING.swap(true, Ordering::AcqRel) {
        return;
    }

    let spawned = thread::Builder::new()
        .name(WATCH_THREAD.into())
        .spawn(watch_chat);

    if let Err(error) = spawned {
        warn!(%error, "starting the chat icon watch failed");
        WATCHING.store(false, Ordering::Release);
    }
}

pub fn drawn_in_chat(message: u64, platforms: u8) {
    let mut known = KNOWN.write();

    let known = known.get_or_insert_with(Known::default);

    if known.drawn_in_chat.len() >= DRAWN_KEPT && !known.drawn_in_chat.contains_key(&message) {
        known.drawn_in_chat.clear();
    }

    known.drawn_in_chat.insert(message, platforms);
}

pub fn refresh_in_background() {
    if REFRESHING.swap(true, Ordering::AcqRel) {
        return;
    }

    let spawned = thread::Builder::new()
        .name(REFRESH_THREAD.into())
        .spawn(|| {
            refresh(&mut CLIENT.lock());
            REFRESHING.store(false, Ordering::Release);
        });

    if let Err(error) = spawned {
        warn!(%error, "starting the platform refresh failed");
        REFRESHING.store(false, Ordering::Release);
    }
}

pub fn platforms_of(user: u64) -> u8 {
    refresh_if_due();

    KNOWN
        .read()
        .as_ref()
        .and_then(|known| known.platforms.users.get(&user).copied())
        .unwrap_or_default()
}

pub fn shows(place: Place) -> bool {
    refresh_if_due();

    KNOWN
        .read()
        .as_ref()
        .is_some_and(|known| known.platforms.shows(place))
}

pub fn owner_of(id: u64) -> Option<u64> {
    let owner = KNOWN
        .read()
        .as_ref()
        .and_then(|known| known.owners.get(&id).copied());

    match owner {
        Some(Owner::User(user)) => return Some(user),
        Some(Owner::Unknown(asked)) if asked.elapsed() < ASK_AGAIN_AFTER => return None,
        _ => {}
    }

    {
        let mut known = KNOWN.write();

        let known = known.get_or_insert_with(Known::default);

        if !known.pending.contains(&id) {
            known.pending.push(id);
        }
    }

    refresh_if_due();

    KNOWN
        .read()
        .as_ref()
        .and_then(|known| match known.owners.get(&id) {
            Some(Owner::User(user)) => Some(*user),
            _ => None,
        })
}

pub fn statuses(platforms: u8) -> impl Iterator<Item = (usize, usize)> {
    (0..PLATFORM_COUNT).filter_map(move |platform| {
        let status = platforms >> (platform as u32 * STATUS_BITS) & STATUS_MASK;

        (status != 0).then(|| (platform, usize::from(status) - 1))
    })
}

pub fn remember_colours(colours: [Option<u32>; STATUS_COUNT]) {
    for (kept, colour) in COLOURS.iter().zip(colours) {
        if let Some(colour) = colour {
            kept.store(colour, Ordering::Relaxed);
        }
    }
}

pub fn status_colour(status: usize) -> u32 {
    match COLOURS[status].load(Ordering::Relaxed) {
        0 => FIXED_COLOURS[status],
        colour => colour,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_platform_with_a_status_gets_an_icon() {
        assert_eq!(
            statuses(0b01_00_11_01).collect::<Vec<_>>(),
            [(0, 0), (1, 2), (3, 0)]
        );
        assert_eq!(statuses(0).count(), 0);
    }

    #[test]
    fn answers_replace_or_update_what_is_known() {
        let mut platforms = Platforms::default();

        platforms.apply(&json!({
            "epoch": 1, "version": 2, "places": 0b10010, "users": [[10, 1], [11, 4]],
        }));

        assert!(platforms.shows(Place::Messages));
        assert!(platforms.shows(Place::DmList));
        assert!(!platforms.shows(Place::MemberList));

        assert_eq!(platforms.question(&[]), "platforms 1 2");
        assert_eq!(platforms.question(&[7, 8]), "platforms 1 2 7 8");

        platforms.apply(&json!({ "epoch": 1, "version": 3, "users": [[10, 0], [12, 16]] }));

        assert_eq!(platforms.users, HashMap::from([(11, 4), (12, 16)]));

        platforms.apply(&json!({ "epoch": 2, "version": 1, "users": [[13, 1]] }));

        assert_eq!(platforms.users, HashMap::from([(13, 1)]));

        platforms.apply(&Value::Null);

        assert_eq!(platforms, Platforms::default());
    }

    #[test]
    fn asked_ids_learn_their_owner_or_that_none_is_known() {
        let now = Instant::now();
        let mut owners = HashMap::new();

        apply_owners(
            &mut owners,
            &[500, 501],
            &json!({ "owners": [[500, 40]] }),
            now,
        );

        assert_eq!(
            owners,
            HashMap::from([(500, Owner::User(40)), (501, Owner::Unknown(now))])
        );
    }

    #[test]
    fn chat_is_outdated_once_until_drawn_again() {
        let mut known = Known::default();

        known.owners.insert(500, Owner::User(40));
        known.owners.insert(501, Owner::Unknown(Instant::now()));
        known.drawn_in_chat.insert(500, 0);
        known.drawn_in_chat.insert(501, 0);

        assert!(!known.catch_up_with_chat());

        known.platforms.users.insert(40, 1);

        assert!(known.catch_up_with_chat());
        assert!(!known.catch_up_with_chat());

        known.owners.insert(501, Owner::User(40));

        assert!(known.catch_up_with_chat());
        assert_eq!(known.drawn_in_chat, HashMap::from([(500, 1), (501, 1)]));
    }

    #[test]
    fn drawn_messages_without_an_owner_are_asked_again() {
        let start = Instant::now();
        let mut known = Known::default();

        known.pending.push(7);
        known.drawn_in_chat.insert(500, 0);
        known.drawn_in_chat.insert(501, 0);
        known.drawn_in_chat.insert(502, 0);
        known.owners.insert(500, Owner::User(40));
        known.owners.insert(501, Owner::Unknown(start));

        let mut asked = known.take_question(start);

        asked.sort_unstable();

        assert_eq!(asked, [7, 502]);

        let mut asked = known.take_question(start + ASK_AGAIN_AFTER);

        asked.sort_unstable();

        assert_eq!(asked, [501, 502]);
    }
}
