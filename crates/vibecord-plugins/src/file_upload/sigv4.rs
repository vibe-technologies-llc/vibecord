use graviola::hashing::{Hash, Sha256, hmac::Hmac};
use vibecord_plugin_api::Timestamp;

use crate::encoding::hex;

pub const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";
const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const SERVICE: &str = "s3";
const TERMINATOR: &str = "aws4_request";

pub struct Keys<'a> {
    pub access: &'a str,
    pub secret: &'a str,
    pub region: &'a str,
}

pub struct Canonical<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub payload: &'a str,
}

pub fn amz_date(now: Timestamp) -> Option<String> {
    let moment = jiff::Timestamp::from_millisecond(now.unix_millis).ok()?;

    Some(moment.strftime("%Y%m%dT%H%M%SZ").to_string())
}

fn keyed(key: impl AsRef<[u8]>, text: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new(key);

    mac.update(text);
    mac.finish().as_ref().to_vec()
}

fn signed_headers(headers: &[(&str, &str)]) -> String {
    let names: Vec<_> = headers.iter().map(|(name, _)| *name).collect();

    names.join(";")
}

fn signature(keys: &Keys<'_>, date: &str, request: &Canonical<'_>) -> String {
    let day = &date[..8];
    let headers: String = request
        .headers
        .iter()
        .map(|(name, value)| format!("{name}:{}\n", value.trim()))
        .collect();

    let canonical = format!(
        "{}\n{}\n{}\n{headers}\n{}\n{}",
        request.method,
        request.path,
        request.query,
        signed_headers(request.headers),
        request.payload,
    );
    let to_sign = format!(
        "{ALGORITHM}\n{date}\n{day}/{}/{SERVICE}/{TERMINATOR}\n{}",
        keys.region,
        hex(Sha256::hash(canonical.as_bytes()).as_ref()),
    );

    let key = [day, keys.region, SERVICE, TERMINATOR]
        .into_iter()
        .fold(format!("AWS4{}", keys.secret).into_bytes(), keyed);

    hex(&keyed(key, &to_sign))
}

pub fn authorization(keys: &Keys<'_>, date: &str, request: &Canonical<'_>) -> String {
    format!(
        "{ALGORITHM} Credential={}/{}/{}/{SERVICE}/{TERMINATOR},SignedHeaders={},Signature={}",
        keys.access,
        &date[..8],
        keys.region,
        signed_headers(request.headers),
        signature(keys, date, request),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: Keys<'static> = Keys {
        access: "AKIAIOSFODNN7EXAMPLE",
        secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        region: "us-east-1",
    };
    const DATE: &str = "20130524T000000Z";
    const HOST: (&str, &str) = ("host", "examplebucket.s3.amazonaws.com");
    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn dates_are_written_as_aws_reads_them() {
        assert_eq!(
            amz_date(Timestamp::from_unix_millis(1_369_353_600_000)).as_deref(),
            Some(DATE)
        );
    }

    #[test]
    fn the_published_get_object_example_signs_the_same() {
        let request = Canonical {
            method: "GET",
            path: "/test.txt",
            query: "",
            headers: &[
                HOST,
                ("range", "bytes=0-9"),
                ("x-amz-content-sha256", EMPTY),
                ("x-amz-date", DATE),
            ],
            payload: EMPTY,
        };

        assert_eq!(
            authorization(&KEYS, DATE, &request),
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,\
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,\
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn the_published_put_object_example_signs_the_same() {
        let payload = "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072";
        let request = Canonical {
            method: "PUT",
            path: "/test%24file.text",
            query: "",
            headers: &[
                ("date", "Fri, 24 May 2013 00:00:00 GMT"),
                HOST,
                ("x-amz-content-sha256", payload),
                ("x-amz-date", DATE),
                ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
            ],
            payload,
        };

        assert_eq!(
            signature(&KEYS, DATE, &request),
            "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
        );
    }

    #[test]
    fn the_published_unsigned_payload_example_signs_the_same() {
        let request = Canonical {
            method: "GET",
            path: "/test.txt",
            query: "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host",
            headers: &[HOST],
            payload: UNSIGNED_PAYLOAD,
        };

        assert_eq!(
            signature(&KEYS, DATE, &request),
            "aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
    }
}
