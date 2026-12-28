pub const SPOILER_PREFIX: &str = "SPOILER_";
const MAX_EXTENSION_LENGTH: usize = 16;

const MEDIA_TYPES: &[(&str, &str)] = &[
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("mp4", "video/mp4"),
    ("webm", "video/webm"),
    ("mov", "video/quicktime"),
    ("mp3", "audio/mpeg"),
    ("m4a", "audio/mp4"),
    ("ogg", "audio/ogg"),
    ("wav", "audio/wav"),
    ("flac", "audio/flac"),
    ("pdf", "application/pdf"),
    ("txt", "text/plain; charset=utf-8"),
    ("zip", "application/zip"),
];

const PLAYABLE_EXTENSIONS: &[(&str, &str)] = &[
    ("mkv", "mp4"),
    ("m4v", "mp4"),
    ("bmp", "jpg"),
    ("jfif", "jpg"),
    ("jpe", "jpg"),
    ("apng", "png"),
    ("oga", "ogg"),
    ("opus", "ogg"),
];

pub fn playable(filename: &str) -> Option<String> {
    let (stem, extension) = filename.rsplit_once('.')?;
    let (_, better) = PLAYABLE_EXTENSIONS
        .iter()
        .find(|(known, _)| extension.eq_ignore_ascii_case(known))?;

    Some(format!("{stem}.{better}"))
}

pub fn extension(filename: &str) -> Option<&str> {
    let (_, extension) = filename.rsplit_once('.')?;
    let is_plain = (1..=MAX_EXTENSION_LENGTH).contains(&extension.len())
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric());

    is_plain.then_some(extension)
}

pub fn media_type(extension: &str) -> Option<&'static str> {
    MEDIA_TYPES
        .iter()
        .find(|(known, _)| extension.eq_ignore_ascii_case(known))
        .map(|(_, media_type)| *media_type)
}

pub fn same_upload(first: &str, second: &str) -> bool {
    first == second
        || playable(first).unwrap_or_else(|| first.to_owned())
            == playable(second).unwrap_or_else(|| second.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_extensions_count() {
        assert_eq!(extension("a.tar.GZ"), Some("GZ"));
        assert_eq!(extension("Makefile"), None);
        assert_eq!(extension("a."), None);
        assert_eq!(extension("a.b c"), None);
        assert_eq!(media_type("PNG"), Some("image/png"));
        assert_eq!(media_type("xyz"), None);
    }

    #[test]
    fn only_listed_extensions_are_renamed() {
        assert_eq!(playable("a.b.MKV").as_deref(), Some("a.b.mp4"));
        assert_eq!(playable("SPOILER_x.bmp").as_deref(), Some("SPOILER_x.jpg"));
        assert_eq!(playable("a.mp4"), None);
        assert_eq!(playable("mkv"), None);
        assert!(same_upload("x.mkv", "x.mp4"));
        assert!(!same_upload("x.mkv", "y.mp4"));
    }
}
