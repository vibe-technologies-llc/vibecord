use std::{
    io,
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    thread,
};

use tracing::warn;
use vibecord_plugin_api::Notice;
use windows::{
    Data::Xml::Dom::XmlDocument,
    UI::Notifications::{ToastNotification, ToastNotificationManager},
    Win32::Foundation::ERROR_FILE_NOT_FOUND,
    core::{HSTRING, Result, h},
};
use windows_registry::{CURRENT_USER, Key};

const APPLICATION_ID: &str = "Vibecord.Vibecord";
const DISPLAY_NAME: &str = "vibecord";
const DISPLAY_NAME_VALUE: &str = "DisplayName";
pub const NOTICE_KEY: &str = r"Software\Classes\AppUserModelId\Vibecord.Vibecord";
const WAITING_TOASTS: usize = 32;
const TITLE_LIMIT: usize = 200;
const BODY_LIMIT: usize = 1000;

fn plain(text: &str, limit: usize) -> String {
    let mut kept: String = text
        .chars()
        .map(|character| match character {
            '\n' => '\n',
            '\u{fffe}' | '\u{ffff}' => ' ',
            character if character.is_control() => ' ',
            character => character,
        })
        .take(limit + 1)
        .collect();

    if let Some((cut, _)) = kept.char_indices().nth(limit) {
        kept.truncate(cut);
        kept.push('…');
    }

    kept
}

fn document(notice: &Notice) -> Result<XmlDocument> {
    let document = XmlDocument::new()?;

    document.LoadXml(h!(
        r#"<toast><visual><binding template="ToastGeneric"><text></text><text></text></binding></visual></toast>"#
    ))?;

    let lines = document.GetElementsByTagName(h!("text"))?;

    for (index, text) in [&notice.title, &notice.body].into_iter().enumerate() {
        let node = document.CreateTextNode(&HSTRING::from(text))?;

        lines.Item(index as u32)?.AppendChild(&node)?;
    }

    Ok(document)
}

fn register(classes: &Key, key: &str) -> io::Result<()> {
    classes
        .create(key)?
        .set_expand_string(DISPLAY_NAME_VALUE, DISPLAY_NAME)?;

    Ok(())
}

fn unregister(classes: &Key, key: &str) -> io::Result<bool> {
    match classes.remove_tree(key) {
        Ok(()) => Ok(true),
        Err(error) if error.code().0 == ERROR_FILE_NOT_FOUND.to_hresult().0 => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub fn forget_registration() -> io::Result<bool> {
    unregister(CURRENT_USER, NOTICE_KEY)
}

fn show(notice: &Notice, registered: &mut bool) -> io::Result<()> {
    if !*registered {
        register(CURRENT_USER, NOTICE_KEY)?;
        *registered = true;
    }

    let toast = ToastNotification::CreateToastNotification(&document(notice)?)?;

    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APPLICATION_ID))?
        .Show(&toast)?;

    Ok(())
}

fn show_each(waiting: Receiver<Notice>) {
    let mut registered = false;

    for notice in waiting {
        if let Err(error) = show(&notice, &mut registered) {
            warn!(%error, "showing a desktop notification failed; it is only in the terminal");
        }
    }
}

fn start_showing() -> Option<SyncSender<Notice>> {
    let (toasts, waiting) = mpsc::sync_channel(WAITING_TOASTS);

    thread::Builder::new()
        .name("vibecord-notices".into())
        .spawn(move || show_each(waiting))
        .inspect_err(|error| warn!(%error, "desktop notifications are unavailable"))
        .ok()
        .map(|_| toasts)
}

#[derive(Default)]
pub(super) struct Notifier {
    toasts: Option<SyncSender<Notice>>,
}

impl Notifier {
    pub(super) async fn show(&mut self, plugin: &str, notice: &Notice) {
        let notice = Notice::new(
            plain(&notice.title, TITLE_LIMIT),
            plain(&notice.body, BODY_LIMIT),
        );

        eprintln!("[{plugin}] {} — {}", notice.title, notice.body);

        if self.toasts.is_none() {
            self.toasts = start_showing();
        }

        match self.toasts.as_ref().map(|toasts| toasts.try_send(notice)) {
            None | Some(Ok(())) => {}

            Some(Err(TrySendError::Full(_))) => {
                warn!(
                    plugin,
                    "Windows is not taking notifications; this one is only in the terminal"
                );
            }

            Some(Err(TrySendError::Disconnected(_))) => self.toasts = None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_is_only_ever_text() {
        let hostile = Notice::new(
            r#"</text><image src="https://example.org/a.png"/>"#,
            r#"]]></text></binding></visual><actions><action content="x" arguments="y"/></actions>&amp;"#,
        );

        let document = document(&hostile).unwrap();
        let count = |tag: &str| {
            document
                .GetElementsByTagName(&HSTRING::from(tag))
                .unwrap()
                .Length()
                .unwrap()
        };
        let line = |index| {
            document
                .GetElementsByTagName(h!("text"))
                .unwrap()
                .Item(index)
                .unwrap()
                .InnerText()
                .unwrap()
                .to_string()
        };

        assert_eq!(count("text"), 2);
        assert_eq!(count("image"), 0);
        assert_eq!(count("actions"), 0);
        assert_eq!(line(0), hostile.title);
        assert_eq!(line(1), hostile.body);
    }

    #[test]
    fn text_a_toast_or_terminal_cannot_hold_is_replaced_and_long_text_is_cut() {
        assert_eq!(plain("a\u{1b}[2J\0b\nc\u{ffff}", 20), "a [2J b\nc ");
        assert_eq!(plain("ęęęę", 4), "ęęęę");
        assert_eq!(plain("ęęęęę", 4), "ęęęę…");
    }

    #[test]
    fn the_registration_holds_only_the_name_and_is_removed_once() {
        let key = format!(r"Software\Classes\Vibecord.Test.{}", std::process::id());

        register(CURRENT_USER, &key).unwrap();
        register(CURRENT_USER, &key).unwrap();

        let written = CURRENT_USER.open(&key).unwrap();
        let values: Vec<String> = written.values().unwrap().map(|(name, _)| name).collect();

        assert_eq!(values, [DISPLAY_NAME_VALUE]);
        assert_eq!(
            written.get_string(DISPLAY_NAME_VALUE).unwrap(),
            DISPLAY_NAME
        );

        drop(written);

        assert!(unregister(CURRENT_USER, &key).unwrap());
        assert!(!unregister(CURRENT_USER, &key).unwrap());
    }

    #[test]
    fn the_key_names_the_id_toasts_are_shown_under() {
        assert!(NOTICE_KEY.ends_with(&format!(r"\{APPLICATION_ID}")));
    }
}
