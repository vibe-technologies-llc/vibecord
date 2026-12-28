use std::{
    collections::HashMap,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

use parking_lot::{Condvar, Mutex};
use serde_json::Value;
use vibecord_control::{Request, Response, known::platform_indicators};

use super::{
    control_feed::{Answer, Due, Pace, Schedule, Source, nudge, settle_owed_redraw},
    main_thread,
};

pub const PLATFORM_COUNT: usize = 4;
pub const STATUS_COUNT: usize = 3;

const FIXED_COLOURS: [u32; STATUS_COUNT] = [0x23a5_5aff, 0xf0b2_32ff, 0xf23f_43ff];
const STATUS_BITS: u32 = 2;
const STATUS_MASK: u8 = 0b11;
const RETRY_AFTER: Duration = Duration::from_secs(1);
const DRAWN_PACE: Pace = Pace {
    fresh_for: Duration::from_millis(100),
    retry_after: RETRY_AFTER,
};
const PENDING_PACE: Pace = Pace {
    fresh_for: Duration::from_millis(20),
    retry_after: RETRY_AFTER,
};
const WATCH_PACE: Pace = Pace {
    fresh_for: Duration::from_millis(500),
    retry_after: RETRY_AFTER,
};
const ASK_AGAIN_AFTER: Duration = Duration::from_millis(100);
const ROW_WAITS_AT_MOST: Duration = Duration::from_millis(50);
const WAIT_AGAIN_AFTER: Duration = Duration::from_secs(1);
const OWNERS_KEPT: usize = 50_000;
const ASK_AT_MOST: usize = 100;
const DRAWN_KEPT: usize = 2_000;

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
    asked: Vec<u64>,
    schedule: Schedule,
    row_waits: bool,
    row_gave_up: Option<Instant>,
    drawn_in_chat: HashMap<u64, u8>,
    drawn_people: HashMap<u64, u8>,
    drawn_places: u8,
}

struct PeoplesPlatforms;

static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
static ANSWERED: Condvar = Condvar::new();
static PEOPLES_PLATFORMS: PeoplesPlatforms = PeoplesPlatforms;
static COLOURS: [AtomicU32; STATUS_COUNT] = [const { AtomicU32::new(0) }; STATUS_COUNT];

impl Known {
    fn shown_for(&self, message: u64) -> u8 {
        match self.owners.get(&message) {
            Some(Owner::User(user)) => self.platforms.of(*user),
            _ => 0,
        }
    }

    fn pace(&self) -> Pace {
        if self.pending.is_empty() {
            DRAWN_PACE
        } else {
            PENDING_PACE
        }
    }

    fn is_chat_watched(&self) -> bool {
        self.platforms.shows(Place::Messages) && !self.drawn_in_chat.is_empty()
    }

    fn due(&self, can_redraw: bool, now: Instant) -> Option<Due> {
        if self.schedule.is_asking() {
            return None;
        }

        if self.row_waits && !self.schedule.is_failing() {
            return Some(Due {
                at: now,
                hurried: true,
            });
        }

        let watched = (can_redraw && self.is_chat_watched())
            .then(|| self.schedule.rests_until(WATCH_PACE).unwrap_or(now));

        self.schedule
            .due_at(self.pace(), now)
            .into_iter()
            .chain(watched)
            .min()
            .map(Due::calmly)
    }

    fn row_may_wait(&self, now: Instant) -> bool {
        let may_show = self.schedule.is_unanswered() || self.platforms.shows(Place::MemberList);
        let is_patient = self
            .row_gave_up
            .is_none_or(|gave_up| now.duration_since(gave_up) >= WAIT_AGAIN_AFTER);

        may_show && is_patient && self.schedule.is_stale(self.pace(), now)
    }

    fn want_the_author(&mut self, message: u64, now: Instant) -> bool {
        let is_asked = match self.owners.get(&message) {
            Some(Owner::User(_)) => true,
            Some(Owner::Unknown(asked)) => now.duration_since(*asked) < ASK_AGAIN_AFTER,
            None => false,
        };

        if is_asked || self.pending.contains(&message) || self.asked.contains(&message) {
            return false;
        }

        self.pending.push(message);

        self.pending.len() == 1
    }

    fn drew_in_chat(&mut self, message: u64) -> u8 {
        let platforms = self.shown_for(message);

        if self.drawn_in_chat.len() >= DRAWN_KEPT && !self.drawn_in_chat.contains_key(&message) {
            self.drawn_in_chat.clear();
        }

        self.drawn_in_chat.insert(message, platforms);

        platforms
    }

    fn drew_a_person(&mut self, user: u64) -> u8 {
        let platforms = self.platforms.of(user);

        if self.drawn_people.len() >= DRAWN_KEPT && !self.drawn_people.contains_key(&user) {
            self.drawn_people.clear();
        }

        self.drawn_people.insert(user, platforms);

        platforms
    }

    fn drew_a_place(&mut self, place: Place) -> bool {
        self.drawn_places |= place.bit();

        self.platforms.shows(place)
    }

    fn catch_up_with_people(&mut self) -> bool {
        let before = self.drawn_people.len();
        let platforms = &self.platforms;

        self.drawn_people
            .retain(|user, drawn| platforms.of(*user) == *drawn);

        self.drawn_people.len() != before
    }

    fn learn(&mut self, answer: &Value, now: Instant) -> bool {
        let asked = std::mem::take(&mut self.asked);
        let places = self.platforms.places;

        self.platforms.apply(answer);
        apply_owners(&mut self.owners, &asked, answer, now);
        self.schedule.answered(now);

        let place_outdated = (places ^ self.platforms.places) & self.drawn_places != 0;
        let chat_outdated = self.catch_up_with_chat();
        let people_outdated = self.catch_up_with_people();

        place_outdated || chat_outdated || people_outdated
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

impl Place {
    fn bit(self) -> u8 {
        1 << self as u8
    }
}

impl Platforms {
    fn of(&self, user: u64) -> u8 {
        self.users.get(&user).copied().unwrap_or_default()
    }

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
        self.places & place.bit() != 0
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

impl Source for PeoplesPlatforms {
    fn name(&self) -> &'static str {
        "people's platforms"
    }

    fn due(&self, now: Instant) -> Option<Due> {
        KNOWN.lock().as_ref()?.due(main_thread::available(), now)
    }

    fn question(&self, now: Instant) -> Option<Request> {
        let mut known = KNOWN.lock();

        let known = known.get_or_insert_with(Known::default);

        known.schedule.begin(now);
        known.row_waits = false;
        known.asked = known.take_question(now);

        Some(Request::Query {
            plugin: platform_indicators::ID.to_owned(),
            question: known.platforms.question(&known.asked),
        })
    }

    fn answered(&self, now: Instant, response: Response) -> Answer {
        let Response::Answer { answer } = response else {
            return Answer::NotUnderstood;
        };

        let outdated = KNOWN
            .lock()
            .get_or_insert_with(Known::default)
            .learn(&answer, now);

        ANSWERED.notify_all();

        if outdated {
            Answer::Changed
        } else {
            Answer::Unchanged
        }
    }

    fn failed(&self, now: Instant) -> bool {
        let is_first = {
            let mut known = KNOWN.lock();

            let known = known.get_or_insert_with(Known::default);
            let asked = std::mem::take(&mut known.asked);

            known.pending.extend(asked);
            known.row_waits = false;

            known.schedule.failed(now)
        };

        ANSWERED.notify_all();

        is_first
    }
}

fn drawing<T>(draw: impl FnOnce(&mut Known) -> (T, bool)) -> T {
    settle_owed_redraw();

    let (drawn, is_news) = {
        let mut known = KNOWN.lock();

        let known = known.get_or_insert_with(Known::default);

        let (drawn, asks_more) = draw(known);
        let newly_wanted = known.schedule.want();

        (drawn, asks_more || newly_wanted)
    };

    if is_news {
        nudge(&PEOPLES_PLATFORMS);
    }

    drawn
}

pub fn refresh_in_background() {
    drawing(|_| ((), false));
}

pub fn platforms_of(user: u64) -> u8 {
    drawing(|known| (known.drew_a_person(user), false))
}

pub fn shows(place: Place) -> bool {
    drawing(|known| (known.drew_a_place(place), false))
}

pub fn platforms_of_author(message: u64) -> u8 {
    drawing(|known| {
        let is_news = known.want_the_author(message, Instant::now());

        (known.drew_in_chat(message), is_news)
    })
}

fn wait_for_a_row() {
    let entered = Instant::now();

    let waits = drawing(|known| {
        let waits = known.row_may_wait(entered);

        known.row_waits |= waits;

        (waits, waits)
    });

    if !waits {
        return;
    }

    let mut known = KNOWN.lock();

    let timed_out = ANSWERED
        .wait_while_until(
            &mut known,
            |known| {
                known
                    .as_ref()
                    .is_some_and(|known| !known.schedule.answers_from(entered))
            },
            entered + ROW_WAITS_AT_MOST,
        )
        .timed_out();

    if timed_out && let Some(known) = known.as_mut() {
        known.row_gave_up = Some(Instant::now());
    }
}

pub fn platforms_in_member_list(user: u64) -> u8 {
    wait_for_a_row();

    KNOWN
        .lock()
        .as_ref()
        .filter(|known| known.platforms.shows(Place::MemberList))
        .map_or(0, |known| known.platforms.of(user))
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

    fn answered(known: &mut Known, answer: Value, now: Instant) -> bool {
        known.schedule.begin(now);
        known.asked = known.take_question(now);

        known.learn(&answer, now)
    }

    fn answer(version: u64, users: Value) -> Value {
        json!({ "epoch": 1, "version": version, "places": 0b111111, "users": users })
    }

    #[test]
    fn only_a_change_to_what_was_drawn_redraws() {
        let now = Instant::now();
        let mut known = Known::default();

        assert!(!answered(&mut known, answer(1, json!([[40, 1]])), now));

        assert!(known.drew_a_place(Place::DmList));
        assert_eq!(known.drew_a_person(40), 1);

        assert!(!answered(&mut known, answer(2, json!([[41, 4]])), now));
        assert!(answered(&mut known, answer(3, json!([[40, 2]])), now));
        assert!(!answered(&mut known, answer(4, json!([[40, 1]])), now));

        assert!(answered(&mut known, Value::Null, now));
    }

    #[test]
    fn an_author_learned_after_the_draw_redraws_chat() {
        let now = Instant::now();
        let mut known = Known::default();

        assert!(known.want_the_author(500, now));
        assert!(!known.want_the_author(500, now));
        assert!(!known.want_the_author(501, now));
        assert_eq!(known.drew_in_chat(500), 0);

        let mut answer = answer(1, json!([[40, 1]]));

        answer["owners"] = json!([[500, 40]]);

        assert!(answered(&mut known, answer, now));
        assert_eq!(known.drew_in_chat(500), 1);
        assert!(!known.want_the_author(501, now));
        assert!(known.want_the_author(501, now + ASK_AGAIN_AFTER));
    }

    #[test]
    fn waiting_messages_are_asked_about_sooner_and_watched_chat_without_a_draw() {
        let now = Instant::now();
        let mut known = Known::default();

        answered(&mut known, answer(1, json!([])), now);

        assert_eq!(known.due(true, now), None);

        known.schedule.want();

        assert_eq!(
            known.due(true, now),
            Some(Due::calmly(now + DRAWN_PACE.fresh_for))
        );

        known.want_the_author(500, now);

        assert_eq!(
            known.due(true, now),
            Some(Due::calmly(now + PENDING_PACE.fresh_for))
        );

        known.drew_in_chat(500);
        answered(&mut known, answer(2, json!([])), now);

        assert_eq!(known.due(false, now), None);
        assert_eq!(
            known.due(true, now),
            Some(Due::calmly(now + WATCH_PACE.fresh_for))
        );
    }

    #[test]
    fn a_member_row_is_let_go_when_vibecord_cannot_be_reached() {
        assert_eq!(platforms_in_member_list(40), 0);

        let known = KNOWN.lock();
        let known = known.as_ref().unwrap();

        assert!(known.schedule.is_failing());
        assert!(known.row_gave_up.is_none());
        assert!(!known.row_waits);
    }

    #[test]
    fn a_member_row_waits_only_for_an_old_answer_and_not_again_after_giving_up() {
        let now = Instant::now();
        let mut known = Known::default();

        assert!(known.row_may_wait(now));

        known.row_waits = true;

        assert_eq!(
            known.due(true, now),
            Some(Due {
                at: now,
                hurried: true,
            })
        );

        answered(&mut known, answer(1, json!([])), now);

        let later = now + DRAWN_PACE.fresh_for;

        assert!(!known.row_may_wait(now));
        assert!(known.row_may_wait(later));

        known.row_gave_up = Some(later);

        assert!(!known.row_may_wait(later));
        assert!(known.row_may_wait(later + WAIT_AGAIN_AFTER));

        known.platforms.places = 0;

        assert!(!known.row_may_wait(later + WAIT_AGAIN_AFTER));
    }
}
