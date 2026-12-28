use vibecord_control::PluginView;

use super::super::ffi::Interner;

const IDS_KEPT: usize = 0x1_0000;
const HEADING_STRINGS_KEPT: usize = 0x2_0000;
const HEADING_WHEN_FULL: (&str, &str) = ("VIBECORD_PAGE_HEADING", "vibecord");
pub(super) const STATIC_TEXT_TAG: u64 = 1;
pub(super) const BORROWED_TEXT: usize = usize::MAX;
static HEADINGS: Interner = Interner::new(HEADING_STRINGS_KEPT);
static IDS: Interner = Interner::new(IDS_KEPT);

#[repr(C)]
pub struct MessageDefault {
    text: *const u8,
    len: usize,
    tag: u64,
    reserved: u64,
}

#[repr(C)]
pub(super) struct MessageArgument {
    pub(super) name: *const u8,
    pub(super) name_len: usize,
    pub(super) value: [usize; 3],
}

pub fn static_default(text: &'static str) -> MessageDefault {
    MessageDefault {
        text: text.as_ptr(),
        len: text.len(),
        tag: STATIC_TEXT_TAG,
        reserved: 0,
    }
}

pub fn static_id(text: String) -> Option<&'static str> {
    IDS.get(&text)
}

pub fn message_hash(key: &str) -> u64 {
    key.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

pub(super) fn description_key(plugin: &PluginView, part: &str, description: &str) -> String {
    let key = message_key(&plugin.id, part);

    if !plugin.faulted {
        return key;
    }

    format!("{key}_{:016X}", message_hash(description))
}

pub fn message_key(plugin: &str, part: &str) -> String {
    let id: String = plugin
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();

    format!("VIBECORD_PLUGIN_{id}_{part}")
}

pub(super) fn heading_text(text: &str) -> (&'static str, &'static str) {
    let key = format!("VIBECORD_PAGE_HEADING_{:016X}", message_hash(text));

    HEADINGS
        .get(&key)
        .zip(HEADINGS.get(text))
        .unwrap_or(HEADING_WHEN_FULL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_keys_are_stable_and_distinct() {
        assert_eq!(
            message_key("message-logger", "NAME"),
            "VIBECORD_PLUGIN_MESSAGE_LOGGER_NAME"
        );
        assert_ne!(
            message_hash("VIBECORD_PLUGIN_A_NAME"),
            message_hash("VIBECORD_PLUGIN_A_DESCRIPTION")
        );
    }
}
