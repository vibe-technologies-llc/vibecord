const WATCH_HOSTS: &[&str] = &[
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
];
const SHORT_HOST: &str = "youtu.be";
const VIDEO_ID_LENGTH: usize = 11;

pub fn valid_id(candidate: &str) -> Option<String> {
    let id = candidate.get(..VIDEO_ID_LENGTH)?;
    let ends = candidate[VIDEO_ID_LENGTH..]
        .chars()
        .next()
        .is_none_or(|next| !next.is_ascii_alphanumeric() && next != '_' && next != '-');
    let well_formed = id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');

    (ends && well_formed).then(|| id.to_owned())
}

pub fn id_from_page(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let host = host.to_ascii_lowercase();

    if host == SHORT_HOST {
        return valid_id(path);
    }

    if !WATCH_HOSTS.contains(&host.as_str()) {
        return None;
    }

    if let Some(short) = path.strip_prefix("shorts/") {
        return valid_id(short);
    }

    let query = path.strip_prefix("watch?")?;

    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("v="))
        .and_then(valid_id)
}

pub fn thumbnail(id: &str) -> String {
    format!("https://i.ytimg.com/vi/{id}/maxresdefault.jpg")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_links_give_their_video_id() {
        for page in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://music.youtube.com/watch?list=x&v=dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ?t=3",
            "http://m.youtube.com/shorts/dQw4w9WgXcQ",
        ] {
            assert_eq!(id_from_page(page).as_deref(), Some("dQw4w9WgXcQ"), "{page}");
        }

        assert_eq!(
            id_from_page("https://example.com/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(id_from_page("https://youtu.be/short"), None);
        assert_eq!(
            thumbnail("dQw4w9WgXcQ"),
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg"
        );
    }
}
