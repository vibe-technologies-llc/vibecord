use serde::{Deserialize, Serialize};
use tracing::warn;
use vibecord_sync::{
    Contents, CryptoError, Envelope, KdfParams, Stored, SyncKey, is_device_id, open, open_name,
    seal,
};

use super::{
    CONFLICT_ATTEMPTS, Outcome, PASSPHRASE_ATTEMPTS, Profile, SHORTEST_PASSPHRASE, SyncError,
    Syncer, fetch, load_profile, lock_profile, now_ms, refusal, save_profile,
};

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub(super) struct PendingKey {
    pub(super) key: String,
    pub(super) kdf: KdfParams,
    if_revision: u64,
}

pub(super) struct NewKey {
    pub(super) key: SyncKey,
    pub(super) kdf: KdfParams,
}

pub(super) struct Shared {
    pub(super) profile: Profile,
    pub(super) key: SyncKey,
    pub(super) revision: u64,
    pub(super) is_empty: bool,
    pub(super) contents: Contents,
}

struct Settled {
    shared: Shared,
    replaced: Option<SyncKey>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Entered {
    AlreadyCurrent,
    Synced(Outcome),
}

impl Profile {
    fn adopt(&mut self, new: &NewKey, generation: u64) {
        if self.kdf.salt != new.kdf.salt {
            self.retired_salts.insert(self.kdf.salt.clone());
        }

        self.key = new.key.encoded();
        self.kdf = new.kdf.clone();
        self.generation = self.generation.max(generation);
        self.pending
            .retain(|pending| pending.kdf.salt != new.kdf.salt);
    }

    fn signed_in_as(&self, other: &Self) -> bool {
        self.token == other.token && self.kdf.salt == other.kdf.salt
    }
}

fn check_generation(profile: &Profile, contents: &Contents) -> Result<(), SyncError> {
    if contents.generation < profile.generation {
        return Err(SyncError::Rollback {
            found: contents.generation,
            known: profile.generation,
        });
    }

    Ok(())
}

impl Syncer {
    pub(super) async fn read_shared(&self) -> Result<Shared, SyncError> {
        for _ in 0..CONFLICT_ATTEMPTS {
            let asked = load_profile(&self.profile_path)?.ok_or(SyncError::NotLoggedIn)?;
            let stored = fetch(&self.client, &asked).await?;

            if let Some(settled) = self.settle(&asked, stored)? {
                if let Some(old) = &settled.replaced {
                    self.reseal_names(&settled.shared.profile, old).await;
                }

                return Ok(settled.shared);
            }
        }

        Err(SyncError::KeptConflicting)
    }

    fn settle(&self, asked: &Profile, stored: Stored) -> Result<Option<Settled>, SyncError> {
        let _lock = lock_profile(&self.profile_path)?;
        let before = load_profile(&self.profile_path)?.ok_or(SyncError::NotLoggedIn)?;

        if !before.signed_in_as(asked) {
            return Ok(None);
        }

        let mut profile = before.clone();

        let mut key = SyncKey::from_encoded(&profile.key)?;
        let mut replaced = None;

        if let Some(device) = stored.device.filter(|device| is_device_id(device)) {
            profile.device_id = Some(device);
        }

        let contents = match &stored.envelope {
            None => Contents::default(),

            Some(envelope) => {
                let salt = &envelope.kdf.salt;

                if profile.retired_salts.contains(salt) {
                    return Err(SyncError::RetiredPassphrase);
                }

                if *salt == profile.kdf.salt {
                    open(&key, &profile.user_id, envelope)?
                } else {
                    let Some(pending) = profile
                        .pending
                        .iter()
                        .find(|pending| pending.kdf.salt == *salt)
                    else {
                        profile.retired_salts.insert(profile.kdf.salt.clone());

                        if profile != before {
                            save_profile(&self.profile_path, &profile)?;
                        }

                        return Err(SyncError::PassphraseChanged);
                    };
                    let new = NewKey {
                        key: SyncKey::from_encoded(&pending.key)?,
                        kdf: pending.kdf.clone(),
                    };
                    let contents = open(&new.key, &profile.user_id, envelope)?;

                    check_generation(&profile, &contents)?;
                    profile.adopt(&new, contents.generation);
                    replaced = Some(std::mem::replace(&mut key, new.key));
                    contents
                }
            }
        };

        check_generation(&profile, &contents)?;
        profile
            .pending
            .retain(|pending| pending.if_revision >= stored.revision);

        if profile != before {
            save_profile(&self.profile_path, &profile)?;
        }

        Ok(Some(Settled {
            shared: Shared {
                profile,
                key,
                revision: stored.revision,
                is_empty: stored.envelope.is_none(),
                contents,
            },
            replaced,
        }))
    }

    fn keep_pending(&self, shared: &Shared, new: &NewKey) -> Result<bool, SyncError> {
        let _lock = lock_profile(&self.profile_path)?;
        let mut profile = load_profile(&self.profile_path)?.ok_or(SyncError::NotLoggedIn)?;

        if !profile.signed_in_as(&shared.profile) {
            return Ok(false);
        }

        profile
            .pending
            .retain(|pending| pending.kdf.salt != new.kdf.salt);
        profile.pending.push(PendingKey {
            key: new.key.encoded(),
            kdf: new.kdf.clone(),
            if_revision: shared.revision,
        });
        save_profile(&self.profile_path, &profile)?;

        Ok(true)
    }

    fn adopt(&self, asked: &Profile, new: &NewKey, generation: u64) -> Result<Profile, SyncError> {
        let _lock = lock_profile(&self.profile_path)?;
        let mut profile = load_profile(&self.profile_path)?
            .filter(|profile| profile.token == asked.token)
            .ok_or(SyncError::NotLoggedIn)?;

        profile.adopt(new, generation);
        save_profile(&self.profile_path, &profile)?;

        Ok(profile)
    }

    pub(super) async fn replace_key(&self, new: &NewKey) -> Result<(), SyncError> {
        for _ in 0..CONFLICT_ATTEMPTS {
            let shared = self.read_shared().await?;

            if shared.profile.kdf.salt == new.kdf.salt {
                return Ok(());
            }

            let generation = shared.contents.generation.max(shared.profile.generation) + 1;
            let envelope = seal(
                &new.key,
                &new.kdf,
                &shared.profile.user_id,
                &Contents {
                    generation,
                    written_at_ms: now_ms(),
                    ..shared.contents.clone()
                },
            )?;

            if !self.keep_pending(&shared, new)? {
                continue;
            }

            let answer = match self
                .store_envelope(&shared.profile, shared.revision, envelope)
                .await
            {
                Ok(answer) => answer,

                Err(source) => {
                    return match self.read_shared().await {
                        Ok(now) if now.profile.kdf.salt == new.kdf.salt => Ok(()),
                        _ => Err(SyncError::PassphraseUnconfirmed(source)),
                    };
                }
            };

            if answer.status == 409 {
                continue;
            }

            if !answer.is_success() {
                return Err(refusal("passphrase change", &answer));
            }

            let adopted = self.adopt(&shared.profile, new, generation)?;

            self.reseal_names(&adopted, &shared.key).await;

            return Ok(());
        }

        Err(SyncError::KeptConflicting)
    }

    async fn reseal_names(&self, profile: &Profile, old: &SyncKey) {
        if let Err(error) = self.try_reseal_names(profile, old).await {
            warn!(error = %crate::launch::report_chain(&error), "device names could not be sealed again; they show as unnamed");
        }
    }

    async fn try_reseal_names(&self, profile: &Profile, old: &SyncKey) -> Result<(), SyncError> {
        let key = SyncKey::from_encoded(&profile.key)?;
        let listed = match self.list_devices(profile).await {
            Err(SyncError::ServerTooOld) => return Ok(()),
            listed => listed?,
        };

        for device in listed.devices {
            let name = device
                .name
                .and_then(|sealed| open_name(old, &profile.user_id, &device.id, &sealed));

            if let Some(name) = name {
                self.name_device(profile, &key, &device.id, &name).await?;
            }
        }

        Ok(())
    }

    async fn envelope_under_a_new_passphrase(
        &self,
    ) -> Result<Option<(Profile, Envelope)>, SyncError> {
        match self.read_shared().await {
            Ok(_) => return Ok(None),
            Err(SyncError::PassphraseChanged) => {}
            Err(error) => return Err(error),
        }

        let profile = load_profile(&self.profile_path)?.ok_or(SyncError::NotLoggedIn)?;
        let stored = fetch(&self.client, &profile).await?;

        Ok(stored.envelope.map(|envelope| (profile, envelope)))
    }

    async fn enter_key(
        &self,
        asked: &Profile,
        envelope: &Envelope,
        key: SyncKey,
    ) -> Result<(), SyncError> {
        let contents = open(&key, &asked.user_id, envelope).map_err(|error| match error {
            CryptoError::Decrypt => SyncError::WrongPassphrase,
            other => other.into(),
        })?;

        if asked.retired_salts.contains(&envelope.kdf.salt) {
            return Err(SyncError::RetiredPassphrase);
        }

        check_generation(asked, &contents)?;

        let old = SyncKey::from_encoded(&asked.key)?;
        let new = NewKey {
            key,
            kdf: envelope.kdf.clone(),
        };
        let adopted = self.adopt(asked, &new, contents.generation)?;

        self.reseal_names(&adopted, &old).await;

        Ok(())
    }
}

pub(super) fn ask_existing_passphrase(
    user_id: &str,
    envelope: &Envelope,
) -> Result<SyncKey, SyncError> {
    for _ in 0..PASSPHRASE_ATTEMPTS {
        let passphrase =
            rpassword::prompt_password("Sync passphrase: ").map_err(SyncError::Passphrase)?;
        let key = envelope.kdf.derive(&passphrase)?;

        match open(&key, user_id, envelope) {
            Ok(_) => return Ok(key),

            Err(CryptoError::Decrypt) => {
                println!("That passphrase does not open the stored settings.")
            }

            Err(error) => return Err(error.into()),
        }
    }

    Err(SyncError::WrongPassphrase)
}

pub(super) fn ask_new_passphrase() -> Result<String, SyncError> {
    println!(
        "Choose a passphrase for your synced settings. They are encrypted with it on this machine, and the server never sees it; every device you sign in asks for it, and it cannot be recovered."
    );

    let first =
        rpassword::prompt_password("New sync passphrase: ").map_err(SyncError::Passphrase)?;

    if first.chars().count() < SHORTEST_PASSPHRASE {
        return Err(SyncError::PassphraseTooShort);
    }

    let second = rpassword::prompt_password("Repeat it: ").map_err(SyncError::Passphrase)?;

    if first != second {
        return Err(SyncError::PassphrasesDiffer);
    }

    Ok(first)
}

fn ask_current_passphrase(profile: &Profile) -> Result<(), SyncError> {
    let key = SyncKey::from_encoded(&profile.key)?;

    for _ in 0..PASSPHRASE_ATTEMPTS {
        let passphrase = rpassword::prompt_password("Current sync passphrase: ")
            .map_err(SyncError::Passphrase)?;

        if profile.kdf.derive(&passphrase)? == key {
            return Ok(());
        }

        println!("That is not the current passphrase.");
    }

    Err(SyncError::WrongPassphrase)
}

pub async fn change_passphrase(
    syncer: &Syncer,
    may_write_documents: bool,
) -> Result<Outcome, SyncError> {
    let outcome = syncer.sync(may_write_documents).await?;
    let profile = load_profile(&syncer.profile_path)?.ok_or(SyncError::NotLoggedIn)?;

    ask_current_passphrase(&profile)?;

    let passphrase = ask_new_passphrase()?;

    if profile.kdf.derive(&passphrase)?.encoded() == profile.key {
        return Err(SyncError::PassphraseUnchanged);
    }

    println!("Deriving the key…");

    let kdf = KdfParams::fresh()?;
    let new = NewKey {
        key: kdf.derive(&passphrase)?,
        kdf,
    };

    syncer.replace_key(&new).await?;

    Ok(outcome)
}

pub async fn enter_passphrase(
    syncer: &Syncer,
    may_write_documents: bool,
) -> Result<Entered, SyncError> {
    let Some((profile, envelope)) = syncer.envelope_under_a_new_passphrase().await? else {
        return Ok(Entered::AlreadyCurrent);
    };

    let key = ask_existing_passphrase(&profile.user_id, &envelope)?;

    syncer.enter_key(&profile, &envelope, key).await?;

    Ok(Entered::Synced(syncer.sync(may_write_documents).await?))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    use vibecord_server::routes::App;
    use vibecord_sync::DeviceName;

    use super::*;
    use crate::sync::{
        CHANGING_PASSPHRASE_PROFILE_VERSION, status,
        tests::two_machines::{Machine, Trio, USER, relay_saving_first, trio},
    };

    const SETTINGS_SAVE: &[u8] = b"PUT /v1/settings";

    #[derive(Clone, Copy, PartialEq)]
    enum Save {
        Lost,
        Unanswered,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Afterwards {
        Reachable,
        Unreachable,
    }

    fn new_key(passphrase: &str) -> NewKey {
        let kdf = KdfParams {
            memory_kib: 64,
            iterations: 1,
            ..KdfParams::fresh().unwrap()
        };

        NewKey {
            key: kdf.derive(passphrase).unwrap(),
            kdf,
        }
    }

    async fn forward_unanswered(client: &mut TcpStream, server: &mut TcpStream) {
        let mut request = [0; 4096];
        let mut answer = [0; 1];

        loop {
            tokio::select! {
                read = client.read(&mut request) => {
                    let read = read.unwrap();

                    server.write_all(&request[..read]).await.unwrap();
                }

                _ = server.read(&mut answer) => return,
            }
        }
    }

    async fn relay(server: &str, save: Save, afterwards: Afterwards) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let upstream = server.trim_start_matches("http://").to_owned();

        tokio::spawn(async move {
            let mut saved = false;

            while let Ok((mut client, _)) = listener.accept().await {
                if saved && afterwards == Afterwards::Unreachable {
                    continue;
                }

                let mut start = [0; SETTINGS_SAVE.len()];
                let mut server = TcpStream::connect(&upstream).await.unwrap();

                client.peek(&mut start).await.unwrap();

                if saved || start != SETTINGS_SAVE {
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;

                    continue;
                }

                saved = true;

                if save == Save::Unanswered {
                    forward_unanswered(&mut client, &mut server).await;
                }
            }
        });

        format!("http://{address}")
    }

    fn stored(app: &App) -> Envelope {
        app.store.settings(USER).unwrap().envelope.unwrap()
    }

    fn revision(trio: &Trio) -> u64 {
        trio.app.store.settings(USER).unwrap().revision
    }

    async fn enter(machine: &Machine, passphrase: &str) -> Result<(), SyncError> {
        let (profile, envelope) = machine
            .syncer
            .envelope_under_a_new_passphrase()
            .await?
            .unwrap();
        let key = envelope.kdf.derive(passphrase)?;

        machine.syncer.enter_key(&profile, &envelope, key).await
    }

    async fn name(machine: &Machine, text: &str) {
        let profile = machine.profile();
        let key = SyncKey::from_encoded(&profile.key).unwrap();
        let device = profile.device_id.clone().unwrap();
        let name = DeviceName::parse(text).unwrap().unwrap();

        machine
            .syncer
            .name_device(&profile, &key, &device, &name)
            .await
            .unwrap();
    }

    async fn names(machine: &Machine) -> Vec<String> {
        machine
            .syncer
            .devices()
            .await
            .unwrap()
            .into_iter()
            .filter_map(|device| device.name)
            .map(|name| name.as_str().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn a_second_machine_enters_the_new_passphrase_and_loses_nothing() {
        let trio = trio().await;

        trio.first.limit(4);
        trio.first.note("shared");
        trio.round().await;
        name(&trio.first, "Desk").await;
        name(&trio.second, "Laptop").await;

        let before = trio.shared();
        let new = new_key("the new passphrase");

        trio.second.syncer.exclude("always").unwrap();
        trio.second.limit(9);
        trio.second.note("unsent");
        trio.first.syncer.replace_key(&new).await.unwrap();

        let after = open(&new.key, USER, &stored(&trio.app)).unwrap();

        assert_eq!(after.plugins, before.plugins);
        assert_eq!(after.documents, before.documents);
        assert_eq!(after.generation, before.generation + 1);
        assert!(open(&trio.key, USER, &stored(&trio.app)).is_err());
        assert!(trio.first.profile().pending.is_empty());

        let kept = trio.second.profile();
        let values = trio.second.values();

        assert!(matches!(
            trio.second.syncer.sync(true).await,
            Err(SyncError::PassphraseChanged)
        ));

        let stopped = trio.second.profile();
        let reason = status(&trio.second.syncer).unwrap().failure.unwrap().reason;

        assert!(reason.contains("vibecord sync passphrase --enter"));
        assert_eq!(
            Profile {
                last_failure: None,
                retired_salts: Default::default(),
                ..stopped.clone()
            },
            kept
        );
        assert_eq!(trio.second.values(), values);
        assert_eq!(trio.second.noted(), "unsent");

        assert!(matches!(
            enter(&trio.second, "a wrong passphrase").await,
            Err(SyncError::WrongPassphrase)
        ));
        assert_eq!(trio.second.profile(), stopped);

        enter(&trio.second, "the new passphrase").await.unwrap();
        trio.second.syncer.sync(true).await.unwrap();
        enter(&trio.third, "the new passphrase").await.unwrap();
        trio.round().await;

        assert_eq!(names(&trio.second).await, ["Desk", "Laptop"]);
        assert_eq!(trio.second.profile().token, kept.token);
        assert_eq!(status(&trio.second.syncer).unwrap().excluded, ["always"]);

        for machine in [&trio.first, &trio.second, &trio.third] {
            assert_eq!(machine.values()["plain"]["limit"], 9);
            assert_eq!(machine.noted(), "unsent");
        }

        assert!(
            trio.second
                .syncer
                .envelope_under_a_new_passphrase()
                .await
                .unwrap()
                .is_none()
        );

        fs::remove_dir_all(&trio.root).unwrap();
    }

    #[tokio::test]
    async fn a_crash_before_the_save_reaches_the_server_leaves_the_old_passphrase_working() {
        let trio = trio().await;

        trio.first.limit(4);
        trio.round().await;
        trio.first
            .point_at(&relay(&trio.url, Save::Lost, Afterwards::Unreachable).await);

        let new = new_key("the new passphrase");

        assert!(matches!(
            trio.first.syncer.replace_key(&new).await,
            Err(SyncError::PassphraseUnconfirmed(_))
        ));

        let crashed = trio.first.profile();

        assert_eq!(crashed.key, trio.key.encoded());
        assert_eq!(crashed.pending[0].key, new.key.encoded());
        assert_eq!(crashed.version, CHANGING_PASSPHRASE_PROFILE_VERSION);

        trio.first.point_at(&trio.url);
        trio.first.syncer.sync(true).await.unwrap();

        assert_eq!(trio.first.profile().pending.len(), 1);

        trio.first.limit(5);
        trio.round().await;

        assert!(trio.first.profile().pending.is_empty());
        assert_eq!(trio.third.values()["plain"]["limit"], 5);

        fs::remove_dir_all(&trio.root).unwrap();
    }

    #[tokio::test]
    async fn a_crash_after_the_save_reached_the_server_continues_with_the_new_passphrase() {
        let trio = trio().await;

        trio.first.limit(4);
        trio.round().await;
        name(&trio.first, "Desk").await;
        trio.first
            .point_at(&relay(&trio.url, Save::Unanswered, Afterwards::Unreachable).await);

        let new = new_key("the new passphrase");

        assert!(matches!(
            trio.first.syncer.replace_key(&new).await,
            Err(SyncError::PassphraseUnconfirmed(_))
        ));
        assert_eq!(trio.first.profile().key, trio.key.encoded());
        assert_eq!(stored(&trio.app).kdf, new.kdf);

        trio.first.point_at(&trio.url);
        trio.first.limit(5);
        trio.first.syncer.sync(true).await.unwrap();

        let settled = trio.first.profile();
        let shared = open(&new.key, USER, &stored(&trio.app)).unwrap();

        assert_eq!(settled.key, new.key.encoded());
        assert!(settled.pending.is_empty());
        assert_eq!(shared.plugins["plain"]["limit"], 5);
        assert_eq!(names(&trio.first).await, ["Desk"]);

        fs::remove_dir_all(&trio.root).unwrap();
    }

    #[tokio::test]
    async fn a_lost_answer_is_settled_by_reading_again() {
        let trio = trio().await;

        trio.first.limit(4);
        trio.round().await;
        trio.first
            .point_at(&relay(&trio.url, Save::Unanswered, Afterwards::Reachable).await);

        let new = new_key("the new passphrase");
        let before = revision(&trio);

        trio.first.syncer.replace_key(&new).await.unwrap();

        assert_eq!(trio.first.profile().key, new.key.encoded());
        assert_eq!(revision(&trio), before + 1);

        fs::remove_dir_all(&trio.root).unwrap();
    }

    #[tokio::test]
    async fn a_save_that_lands_long_after_the_crash_is_still_opened() {
        let trio = trio().await;

        trio.first.limit(4);
        trio.round().await;

        let first_try = new_key("the new passphrase");
        let second_try = new_key("another new passphrase");

        for attempt in [&first_try, &second_try] {
            trio.first
                .point_at(&relay(&trio.url, Save::Lost, Afterwards::Unreachable).await);

            assert!(trio.first.syncer.replace_key(attempt).await.is_err());
        }

        trio.first.point_at(&trio.url);
        trio.first.syncer.sync(true).await.unwrap();

        let mut contents = trio.shared();

        contents.generation += 1;

        let late = seal(&first_try.key, &first_try.kdf, USER, &contents).unwrap();

        trio.app
            .store
            .save_settings(USER, revision(&trio), late)
            .unwrap();
        trio.first.syncer.sync(true).await.unwrap();

        assert_eq!(trio.first.profile().key, first_try.key.encoded());
        assert!(trio.first.profile().pending.is_empty());

        fs::remove_dir_all(&trio.root).unwrap();
    }

    #[tokio::test]
    async fn a_change_that_meets_another_save_keeps_what_was_saved() {
        let trio = trio().await;

        trio.first.limit(4);
        trio.round().await;
        trio.third.enable("always");
        trio.first
            .point_at(&relay_saving_first(&trio.url, trio.third.syncer).await);

        let new = new_key("the new passphrase");

        trio.first.syncer.replace_key(&new).await.unwrap();

        let shared = open(&new.key, USER, &stored(&trio.app)).unwrap();

        assert_eq!(shared.plugins["always"]["enabled"], true);
        assert_eq!(shared.plugins["plain"]["limit"], 4);
        assert!(trio.first.profile().pending.is_empty());

        trio.first.syncer.sync(true).await.unwrap();

        assert_eq!(trio.first.values()["always"]["enabled"], true);

        fs::remove_dir_all(&trio.root).unwrap();
    }

    #[tokio::test]
    async fn settings_under_the_replaced_passphrase_are_refused_when_served_again() {
        let trio = trio().await;

        trio.first.limit(4);
        trio.round().await;

        let old = stored(&trio.app);

        trio.first
            .syncer
            .replace_key(&new_key("the new passphrase"))
            .await
            .unwrap();

        assert!(trio.second.syncer.sync(true).await.is_err());

        enter(&trio.third, "the new passphrase").await.unwrap();
        trio.app
            .store
            .save_settings(USER, revision(&trio), old)
            .unwrap();

        for machine in [&trio.first, &trio.second, &trio.third] {
            assert!(matches!(
                machine.syncer.sync(true).await,
                Err(SyncError::RetiredPassphrase)
            ));
            assert!(matches!(
                enter(machine, "a long enough passphrase").await,
                Err(SyncError::RetiredPassphrase)
            ));
        }

        fs::remove_dir_all(&trio.root).unwrap();
    }

    #[tokio::test]
    async fn older_settings_under_the_new_passphrase_are_a_rollback() {
        let trio = trio().await;

        trio.first.limit(4);
        trio.round().await;

        let new = new_key("the new passphrase");
        let mut contents = trio.shared();

        contents.generation -= 1;

        let older = seal(&new.key, &new.kdf, USER, &contents).unwrap();

        trio.app
            .store
            .save_settings(USER, revision(&trio), older)
            .unwrap();

        assert!(matches!(
            enter(&trio.second, "the new passphrase").await,
            Err(SyncError::Rollback { .. })
        ));
        assert_eq!(trio.second.profile().key, trio.key.encoded());

        fs::remove_dir_all(&trio.root).unwrap();
    }

    #[tokio::test]
    async fn a_sync_under_way_while_the_key_changes_does_not_bring_the_old_key_back() {
        let trio = trio().await;

        trio.first.limit(4);
        trio.round().await;

        let under_way = trio.first.profile();
        let new = new_key("the new passphrase");

        trio.first.syncer.replace_key(&new).await.unwrap();

        let changed = trio.first.profile();

        trio.first
            .syncer
            .save_synced(under_way, &Default::default())
            .unwrap();

        let saved = trio.first.profile();

        assert_eq!(saved.key, new.key.encoded());
        assert_eq!(saved.kdf, new.kdf);
        assert_eq!(saved.generation, changed.generation);

        fs::remove_dir_all(&trio.root).unwrap();
    }
}
