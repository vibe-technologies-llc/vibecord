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

pub fn same_upload(first: &str, second: &str) -> bool {
    first == second
        || playable(first).unwrap_or_else(|| first.to_owned())
            == playable(second).unwrap_or_else(|| second.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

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
