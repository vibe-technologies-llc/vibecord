use serde_json::Value;
use vibecord_surface::MediaHosts;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Emoji {
    pub name: String,
    pub id: String,
    pub animated: bool,
}

impl Emoji {
    pub fn markdown(&self) -> String {
        let prefix = if self.animated { "a" } else { "" };

        format!("<{prefix}:{}:{}>", self.name, self.id)
    }

    pub fn image_url(&self, media: &MediaHosts) -> String {
        let extension = if self.animated { "gif" } else { "png" };

        format!("https://{}/emojis/{}.{extension}", media.cdn, self.id)
    }
}

pub fn parse_tag(tag: &str) -> Option<Emoji> {
    let (animated, rest) = match tag.strip_prefix("a:") {
        Some(rest) => (true, rest),
        None => (false, tag.strip_prefix(':')?),
    };
    let (name, id) = rest.split_once(':')?;

    let valid_name = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    let valid_id = !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit());

    (valid_name && valid_id).then(|| Emoji {
        name: name.to_owned(),
        id: id.to_owned(),
        animated,
    })
}

pub fn emojis(message: &Value) -> Vec<Emoji> {
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();

    let written = content
        .split('<')
        .skip(1)
        .filter_map(|piece| piece.split_once('>'))
        .filter_map(|(tag, _)| parse_tag(tag));

    let reacted = message
        .get("reactions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|reaction| {
            let emoji = reaction.get("emoji")?;

            Some(Emoji {
                name: emoji.get("name")?.as_str()?.to_owned(),
                id: emoji.get("id")?.as_str()?.to_owned(),
                animated: emoji.get("animated").and_then(Value::as_bool) == Some(true),
            })
        });

    let mut found: Vec<Emoji> = Vec::new();

    for emoji in written.chain(reacted) {
        if !found.iter().any(|known| known.id == emoji.id) {
            found.push(emoji);
        }
    }

    found
}
