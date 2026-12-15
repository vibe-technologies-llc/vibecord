use vibecord_plugin_api::Options;

pub const OPTIONS: Options = &[
    ("playing", "Playing"),
    ("streaming", "Streaming"),
    ("listening", "Listening"),
    ("watching", "Watching"),
    ("competing", "Competing"),
];

pub const CODES: [u64; 5] = [0, 1, 2, 3, 5];

pub const STREAMING: u64 = CODES[1];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_option_has_a_code() {
        assert_eq!(OPTIONS.len(), CODES.len());
    }
}
