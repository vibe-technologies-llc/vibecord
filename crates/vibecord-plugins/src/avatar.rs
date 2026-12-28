use serde_json::Value;
use vibecord_plugin_api::Snowflake;
use vibecord_surface::MediaHosts;

const ANIMATED_PREFIX: &str = "a_";
const NEW_USERNAME_AVATARS: u64 = 6;
const LEGACY_AVATARS: u64 = 5;

pub fn cdn_image(media: &MediaHosts, path: &str, hash: &str, size: u32) -> String {
    cdn_image_as(media, path, hash, "png", size)
}

pub fn cdn_image_as(media: &MediaHosts, path: &str, hash: &str, still: &str, size: u32) -> String {
    let extension = if hash.starts_with(ANIMATED_PREFIX) {
        "gif"
    } else {
        still
    };

    format!(
        "https://{}/{path}/{hash}.{extension}?size={size}",
        media.cdn
    )
}

pub fn default_avatar(media: &MediaHosts, user: &Value, id: Snowflake) -> String {
    let legacy = user
        .get("discriminator")
        .and_then(Value::as_str)
        .and_then(|discriminator| discriminator.parse::<u64>().ok())
        .filter(|discriminator| *discriminator != 0);

    let index = match legacy {
        Some(discriminator) => discriminator % LEGACY_AVATARS,
        None => (id.0 >> 22) % NEW_USERNAME_AVATARS,
    };

    format!("https://{}/embed/avatars/{index}.png", media.cdn)
}

pub fn user_avatar(media: &MediaHosts, user: &Value, id: Snowflake, size: u32) -> String {
    match user
        .get("avatar")
        .and_then(Value::as_str)
        .filter(|hash| !hash.is_empty())
    {
        Some(hash) => cdn_image(media, &format!("avatars/{id}"), hash, size),
        None => default_avatar(media, user, id),
    }
}

pub fn still_avatar(media: &MediaHosts, user: &Value, id: Snowflake, size: u32) -> String {
    match user
        .get("avatar")
        .and_then(Value::as_str)
        .filter(|hash| !hash.is_empty())
    {
        Some(hash) => format!("https://{}/avatars/{id}/{hash}.png?size={size}", media.cdn),
        None => default_avatar(media, user, id),
    }
}
