use std::io::{self, Write};

use http::Method;
use vibecord_sync::{
    DEVICES_ROUTE, DeviceList, DeviceName, ErrorBody, Incoming, NAME_SEGMENT, NameRequest,
    OWN_DEVICE, Outgoing, SyncKey, UNKNOWN_DEVICE, is_device_id, open_name, seal_name,
};

use super::{Profile, SyncError, Syncer, load_profile, refusal};

const LIST: &str = "device list";
const REVOKE: &str = "device sign-out";
const NAME: &str = "device name";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: Option<DeviceName>,
    pub signed_in_at: u64,
    pub last_used_day: Option<u64>,
    pub current: bool,
}

fn device_refusal(step: &'static str, answer: &Incoming) -> SyncError {
    let code = answer.json::<ErrorBody>().map(|body| body.error);

    match (answer.status, code.as_deref()) {
        (404, Some(UNKNOWN_DEVICE)) => SyncError::UnknownDevice,
        (404 | 405, _) => SyncError::ServerTooOld,
        (409, Some(OWN_DEVICE)) => SyncError::OwnDevice,
        _ => refusal(step, answer),
    }
}

impl Syncer {
    pub(super) async fn list_devices(&self, profile: &Profile) -> Result<DeviceList, SyncError> {
        let answer = self
            .client
            .send(
                Outgoing::new(Method::GET, format!("{}{DEVICES_ROUTE}", profile.server))
                    .bearer(&profile.token),
            )
            .await?;

        if !answer.is_success() {
            return Err(device_refusal(LIST, &answer));
        }

        answer
            .json::<DeviceList>()
            .filter(|list| list.devices.iter().all(|device| is_device_id(&device.id)))
            .ok_or(SyncError::Unreadable { step: LIST })
    }

    pub(super) async fn name_device(
        &self,
        profile: &Profile,
        key: &SyncKey,
        device: &str,
        name: &DeviceName,
    ) -> Result<(), SyncError> {
        let sealed = seal_name(key, &profile.user_id, device, name)
            .map_err(vibecord_sync::CryptoError::from)?;
        let answer = self
            .client
            .send(
                Outgoing::new(
                    Method::PUT,
                    format!("{}{DEVICES_ROUTE}/{device}/{NAME_SEGMENT}", profile.server),
                )
                .bearer(&profile.token)
                .json(&NameRequest { name: sealed }),
            )
            .await?;

        if answer.is_success() {
            Ok(())
        } else {
            Err(device_refusal(NAME, &answer))
        }
    }

    pub async fn devices(&self) -> Result<Vec<Device>, SyncError> {
        let profile = load_profile(&self.profile_path)?.ok_or(SyncError::NotLoggedIn)?;
        let key = SyncKey::from_encoded(&profile.key)?;
        let listed = self.list_devices(&profile).await?;

        Ok(listed
            .devices
            .into_iter()
            .map(|entry| Device {
                name: entry
                    .name
                    .and_then(|sealed| open_name(&key, &profile.user_id, &entry.id, &sealed)),
                id: entry.id,
                signed_in_at: entry.created_at,
                last_used_day: entry.last_used_day,
                current: entry.current,
            })
            .collect())
    }

    pub async fn revoke_device(&self, device: &str) -> Result<(), SyncError> {
        let profile = load_profile(&self.profile_path)?.ok_or(SyncError::NotLoggedIn)?;

        if !is_device_id(device) {
            return Err(SyncError::UnknownDevice);
        }

        let answer = self
            .client
            .send(
                Outgoing::new(
                    Method::DELETE,
                    format!("{}{DEVICES_ROUTE}/{device}", profile.server),
                )
                .bearer(&profile.token),
            )
            .await?;

        if answer.is_success() {
            Ok(())
        } else {
            Err(device_refusal(REVOKE, &answer))
        }
    }
}

pub(super) fn ask_device_name() -> Option<DeviceName> {
    println!(
        "A name helps you tell your devices apart in `vibecord sync devices`. It is encrypted like the settings; leave it empty for none."
    );

    loop {
        let mut line = String::new();

        print!("Name for this device: ");
        io::stdout().flush().ok()?;
        io::stdin().read_line(&mut line).ok()?;

        match DeviceName::parse(&line) {
            Ok(name) => return name,
            Err(error) => println!("{error}."),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use vibecord_server::store::Store;

    use super::*;
    use crate::sync::{
        LogoutOutcome, logout,
        tests::two_machines::{Machine, USER, trio},
    };

    fn name(text: &str) -> DeviceName {
        DeviceName::parse(text).unwrap().unwrap()
    }

    async fn own_id(machine: &Machine) -> String {
        machine
            .syncer
            .devices()
            .await
            .unwrap()
            .into_iter()
            .find(|device| device.current)
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn a_device_signed_out_from_another_can_no_longer_sync() {
        let trio = trio().await;

        trio.first.limit(4);
        trio.round().await;

        let first = own_id(&trio.first).await;
        let second = own_id(&trio.second).await;
        let profile = trio.first.profile();

        trio.first
            .syncer
            .name_device(&profile, &trio.key, &first, &name("Desk"))
            .await
            .unwrap();

        let listed = trio.second.syncer.devices().await.unwrap();
        let desk = listed.iter().find(|device| device.id == first).unwrap();

        assert_eq!(listed.len(), 3);
        assert_eq!(desk.name, Some(name("Desk")));
        assert!(!desk.current && desk.last_used_day.is_some());
        assert_eq!(
            listed.iter().filter(|device| device.name.is_none()).count(),
            2
        );
        assert_eq!(profile.device_id.as_deref(), Some(first.as_str()));

        assert!(matches!(
            trio.first.syncer.revoke_device(&first).await,
            Err(SyncError::OwnDevice)
        ));

        trio.first.syncer.revoke_device(&second).await.unwrap();

        assert!(matches!(
            trio.first.syncer.revoke_device(&second).await,
            Err(SyncError::UnknownDevice)
        ));
        assert!(matches!(
            trio.first.syncer.revoke_device("../account").await,
            Err(SyncError::UnknownDevice)
        ));

        trio.second.limit(9);

        assert!(matches!(
            trio.second.syncer.sync(true).await,
            Err(SyncError::SignedOut)
        ));
        assert!(matches!(
            trio.second.syncer.devices().await,
            Err(SyncError::SignedOut)
        ));

        trio.third.syncer.sync(true).await.unwrap();

        assert_eq!(trio.third.values()["plain"]["limit"], 4);

        fs::remove_dir_all(&trio.root).unwrap();
    }

    #[tokio::test]
    async fn a_name_sealed_with_another_key_is_shown_as_none() {
        let trio = trio().await;
        let id = own_id(&trio.first).await;
        let other = SyncKey::from_encoded(&vibecord_sync::encode(&[7; 32])).unwrap();

        trio.first
            .syncer
            .name_device(&trio.first.profile(), &other, &id, &name("Desk"))
            .await
            .unwrap();

        let listed = trio.first.syncer.devices().await.unwrap();

        assert!(listed.iter().all(|device| device.name.is_none()));

        fs::remove_dir_all(&trio.root).unwrap();
    }

    #[tokio::test]
    async fn an_offline_logout_names_the_device_another_machine_can_sign_out() {
        let trio = trio().await;

        trio.round().await;
        trio.first.point_at("http://127.0.0.1:1");

        let LogoutOutcome::TokenLeft { device: Some(left) } =
            logout(&trio.first.syncer, false).await.unwrap()
        else {
            panic!("the token of an offline logout is left on the server");
        };

        assert!(!trio.first.syncer.is_set_up());

        trio.second.syncer.revoke_device(&left).await.unwrap();

        assert_eq!(trio.app.store.signed_in("token-of-first").unwrap(), None);
        assert_eq!(
            logout(&trio.second.syncer, false).await.unwrap(),
            LogoutOutcome::Revoked
        );

        fs::remove_dir_all(&trio.root).unwrap();
    }

    #[tokio::test]
    async fn a_token_from_before_ids_syncs_and_is_listed() {
        let trio = trio().await;
        let tokens = trio.root.join("server/tokens.json");
        let mut records: serde_json::Value =
            serde_json::from_slice(&fs::read(&tokens).unwrap()).unwrap();

        for record in records.as_array_mut().unwrap() {
            let record = record.as_object_mut().unwrap();

            record.retain(|field, _| ["hash", "user_id", "created_at"].contains(&field.as_str()));
        }

        fs::write(&tokens, records.to_string()).unwrap();
        Store::open(&trio.root.join("server")).unwrap();
        trio.first.limit(4);
        trio.round().await;

        let listed = trio.first.syncer.devices().await.unwrap();

        assert_eq!(listed.len(), 3);
        assert_eq!(trio.second.values()["plain"]["limit"], 4);
        assert!(trio.app.store.settings(USER).unwrap().envelope.is_some());

        fs::remove_dir_all(&trio.root).unwrap();
    }

    #[tokio::test]
    async fn a_server_without_device_routes_is_called_too_old() {
        const NOT_FOUND: &str = "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: 21\r\nConnection: close\r\n\r\n{\"error\":\"not_found\"}";

        let trio = trio().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = [0; 4096];

                let _ = stream.read(&mut request).await;
                let _ = stream.write_all(NOT_FOUND.as_bytes()).await;
            }
        });
        trio.first.point_at(&format!("http://{address}"));

        assert!(matches!(
            trio.first.syncer.devices().await,
            Err(SyncError::ServerTooOld)
        ));
        assert!(matches!(
            trio.first.syncer.revoke_device("0123456789abcdef").await,
            Err(SyncError::ServerTooOld)
        ));

        fs::remove_dir_all(&trio.root).unwrap();
    }
}
