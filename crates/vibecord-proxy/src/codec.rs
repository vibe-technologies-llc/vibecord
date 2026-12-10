use flate2::{Compress, Compression, FlushCompress};
use tokio_tungstenite::tungstenite::Message;
use vibecord_surface::TransportCompression;

use crate::ProxyError;

const ZSTD_MAGIC: u32 = 0xFD2F_B528;
const ZSTD_FRAME_DESCRIPTOR: u8 = 0x00;
const ZSTD_WINDOW_LOG_17: u8 = 0x38;
const ZSTD_MAX_BLOCK: usize = 128 * 1024;
const ZSTD_RAW_BLOCK: u32 = 0;
const ZLIB_SYNC_TRAILER: [u8; 4] = [0x00, 0x00, 0xFF, 0xFF];

pub enum GatewayEncoder {
    Plain,
    Zstd { header_written: bool },
    Zlib(Box<Compress>),
}

impl GatewayEncoder {
    pub fn new(compression: Option<TransportCompression>) -> Self {
        match compression {
            None => Self::Plain,
            Some(TransportCompression::ZstdStream) => Self::Zstd {
                header_written: false,
            },
            Some(TransportCompression::ZlibStream) => {
                Self::Zlib(Box::new(Compress::new(Compression::fast(), true)))
            }
        }
    }

    pub fn encode(&mut self, payload: String) -> Result<Message, ProxyError> {
        match self {
            Self::Plain => Ok(Message::text(payload)),
            Self::Zstd { header_written } => Ok(Message::binary(zstd_raw_chunk(
                header_written,
                payload.as_bytes(),
            ))),
            Self::Zlib(compress) => Ok(Message::binary(zlib_sync_chunk(
                compress,
                payload.as_bytes(),
            )?)),
        }
    }
}

fn zstd_raw_chunk(header_written: &mut bool, payload: &[u8]) -> Vec<u8> {
    let blocks = payload.len().div_ceil(ZSTD_MAX_BLOCK).max(1);
    let mut output = Vec::with_capacity(payload.len() + blocks * 3 + 6);

    if !*header_written {
        output.extend_from_slice(&ZSTD_MAGIC.to_le_bytes());
        output.push(ZSTD_FRAME_DESCRIPTOR);
        output.push(ZSTD_WINDOW_LOG_17);
        *header_written = true;
    }

    for block in payload.chunks(ZSTD_MAX_BLOCK) {
        let header = (u32::try_from(block.len()).expect("blocks are at most 128 KiB") << 3)
            | (ZSTD_RAW_BLOCK << 1);

        output.extend_from_slice(&header.to_le_bytes()[..3]);
        output.extend_from_slice(block);
    }

    output
}

fn zlib_sync_chunk(compress: &mut Compress, payload: &[u8]) -> Result<Vec<u8>, ProxyError> {
    let start = compress.total_in();
    let mut output = Vec::with_capacity(payload.len() / 2 + 64);

    loop {
        if output.capacity() - output.len() < 64 {
            output.reserve(payload.len().max(1024));
        }

        let consumed =
            usize::try_from(compress.total_in() - start).expect("consumed bytes fit in memory");

        compress.compress_vec(&payload[consumed..], &mut output, FlushCompress::Sync)?;

        let done = usize::try_from(compress.total_in() - start)
            .expect("consumed bytes fit in memory")
            == payload.len();

        if done && output.len() < output.capacity() && output.ends_with(&ZLIB_SYNC_TRAILER) {
            return Ok(output);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use flate2::{Decompress, FlushDecompress};

    use super::*;

    fn bytes(message: Message) -> Vec<u8> {
        match message {
            Message::Binary(bytes) => bytes.to_vec(),
            other => panic!("expected a binary frame, got {other:?}"),
        }
    }

    #[test]
    fn zstd_stream_decodes_to_the_concatenated_payloads() {
        let mut encoder = GatewayEncoder::new(Some(TransportCompression::ZstdStream));
        let large = "x".repeat(ZSTD_MAX_BLOCK * 2 + 17);
        let payloads = [
            r#"{"op":10}"#.to_owned(),
            large,
            r#"{"op":0,"t":"READY"}"#.to_owned(),
        ];

        let mut stream = Vec::new();

        for payload in &payloads {
            stream.extend(bytes(encoder.encode(payload.clone()).unwrap()));
        }
        stream.extend_from_slice(&[0x01, 0x00, 0x00]);

        let mut decoded = Vec::new();

        ruzstd::decoding::StreamingDecoder::new(&mut stream.as_slice())
            .unwrap()
            .read_to_end(&mut decoded)
            .unwrap();

        assert_eq!(decoded, payloads.concat().into_bytes());
    }

    #[test]
    fn zstd_header_is_written_once() {
        let mut encoder = GatewayEncoder::new(Some(TransportCompression::ZstdStream));

        let first = bytes(encoder.encode("a".into()).unwrap());
        let second = bytes(encoder.encode("b".into()).unwrap());

        assert_eq!(&first[..4], &ZSTD_MAGIC.to_le_bytes());
        assert_eq!(first.len(), 6 + 3 + 1);
        assert_eq!(second.len(), 3 + 1);
    }

    #[test]
    fn zlib_stream_messages_each_end_in_a_sync_flush() {
        let mut encoder = GatewayEncoder::new(Some(TransportCompression::ZlibStream));
        let mut inflater = Decompress::new(true);

        for payload in [
            r#"{"op":10}"#.to_owned(),
            "y".repeat(300_000),
            r#"{"op":11}"#.to_owned(),
        ] {
            let chunk = bytes(encoder.encode(payload.clone()).unwrap());

            assert!(chunk.ends_with(&ZLIB_SYNC_TRAILER));

            let mut output = Vec::with_capacity(payload.len() + 64);

            inflater
                .decompress_vec(&chunk, &mut output, FlushDecompress::Sync)
                .unwrap();

            assert_eq!(output, payload.into_bytes());
        }
    }

    #[test]
    fn plain_encoder_sends_text() {
        let mut encoder = GatewayEncoder::new(None);

        assert_eq!(encoder.encode("hi".into()).unwrap(), Message::text("hi"));
    }
}
