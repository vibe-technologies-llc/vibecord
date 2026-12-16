use serde_json::{Map, Number, Value};

const VERSION: u8 = 131;
const NEW_FLOAT: u8 = 70;
const SMALL_INTEGER: u8 = 97;
const INTEGER: u8 = 98;
const FLOAT: u8 = 99;
const ATOM: u8 = 100;
const SMALL_TUPLE: u8 = 104;
const LARGE_TUPLE: u8 = 105;
const NIL: u8 = 106;
const STRING: u8 = 107;
const LIST: u8 = 108;
const BINARY: u8 = 109;
const SMALL_BIG: u8 = 110;
const LARGE_BIG: u8 = 111;
const SMALL_ATOM: u8 = 115;
const MAP: u8 = 116;
const ATOM_UTF8: u8 = 118;
const SMALL_ATOM_UTF8: u8 = 119;
const FLOAT_TEXT_LENGTH: usize = 31;
const MAX_DEPTH: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EtfKeys {
    Atom,
    Binary,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum EtfError {
    #[error("the payload does not start with ETF version 131")]
    BadVersion,
    #[error("the payload ends inside a term")]
    Truncated,
    #[error("the payload has {count} bytes after its term")]
    TrailingBytes { count: usize },
    #[error("ETF tag {tag} has no JSON form vibecord bridges")]
    UnsupportedTag { tag: u8 },
    #[error("a map key with ETF tag {tag} has no JSON form")]
    UnsupportedKey { tag: u8 },
    #[error("a binary or atom is not UTF-8")]
    NotUtf8,
    #[error("an integer of {bytes} bytes does not fit 64 bits")]
    IntegerTooLarge { bytes: usize },
    #[error("a float is not finite or not readable")]
    BadFloat,
    #[error("a list ends in an improper tail")]
    ImproperList,
    #[error("terms nest deeper than {MAX_DEPTH}")]
    TooDeep,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    keys: Option<EtfKeys>,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], EtfError> {
        let end = self.at.checked_add(count).ok_or(EtfError::Truncated)?;
        let slice = self.bytes.get(self.at..end).ok_or(EtfError::Truncated)?;

        self.at = end;
        Ok(slice)
    }

    fn byte(&mut self) -> Result<u8, EtfError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<usize, EtfError> {
        let bytes = self.take(2)?;

        Ok(usize::from(u16::from_be_bytes([bytes[0], bytes[1]])))
    }

    fn u32(&mut self) -> Result<usize, EtfError> {
        let bytes = self.take(4)?;

        usize::try_from(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .map_err(|_| EtfError::Truncated)
    }

    fn text(&mut self, length: usize) -> Result<String, EtfError> {
        String::from_utf8(self.take(length)?.to_vec()).map_err(|_| EtfError::NotUtf8)
    }

    fn atom(&mut self, tag: u8) -> Result<String, EtfError> {
        let length = match tag {
            SMALL_ATOM | SMALL_ATOM_UTF8 => usize::from(self.byte()?),
            _ => self.u16()?,
        };

        self.text(length)
    }

    fn big(&mut self, digits: usize) -> Result<Value, EtfError> {
        let negative = self.byte()? != 0;
        let magnitude = self.take(digits)?;

        if magnitude.iter().skip(8).any(|byte| *byte != 0) {
            return Err(EtfError::IntegerTooLarge { bytes: digits });
        }

        let value = magnitude
            .iter()
            .take(8)
            .rev()
            .fold(0_u64, |value, byte| (value << 8) | u64::from(*byte));

        if !negative {
            return Ok(Value::Number(value.into()));
        }

        0_i64
            .checked_sub_unsigned(value)
            .map(|value| Value::Number(value.into()))
            .ok_or(EtfError::IntegerTooLarge { bytes: digits })
    }

    fn key(&mut self) -> Result<String, EtfError> {
        let tag = self.byte()?;

        let (key, style) = match tag {
            ATOM | SMALL_ATOM | ATOM_UTF8 | SMALL_ATOM_UTF8 => (self.atom(tag)?, EtfKeys::Atom),

            BINARY => {
                let length = self.u32()?;

                (self.text(length)?, EtfKeys::Binary)
            }

            other => return Err(EtfError::UnsupportedKey { tag: other }),
        };

        self.keys.get_or_insert(style);
        Ok(key)
    }

    fn list(&mut self, length: usize, depth: usize) -> Result<Vec<Value>, EtfError> {
        (0..length).map(|_| self.term(depth + 1)).collect()
    }

    fn term(&mut self, depth: usize) -> Result<Value, EtfError> {
        if depth > MAX_DEPTH {
            return Err(EtfError::TooDeep);
        }

        let tag = self.byte()?;

        Ok(match tag {
            SMALL_INTEGER => Value::Number(self.byte()?.into()),

            INTEGER => {
                let bytes = self.take(4)?;

                Value::Number(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]).into())
            }

            NEW_FLOAT => {
                let bytes = self.take(8)?;
                let value = f64::from_be_bytes(bytes.try_into().map_err(|_| EtfError::Truncated)?);

                Number::from_f64(value)
                    .map(Value::Number)
                    .ok_or(EtfError::BadFloat)?
            }

            FLOAT => {
                let text = self.text(FLOAT_TEXT_LENGTH)?;
                let value: f64 = text
                    .trim_end_matches('\0')
                    .trim()
                    .parse()
                    .map_err(|_| EtfError::BadFloat)?;

                Number::from_f64(value)
                    .map(Value::Number)
                    .ok_or(EtfError::BadFloat)?
            }

            ATOM | SMALL_ATOM | ATOM_UTF8 | SMALL_ATOM_UTF8 => match self.atom(tag)?.as_str() {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                "nil" | "null" => Value::Null,
                other => Value::String(other.to_owned()),
            },

            SMALL_TUPLE => {
                let arity = usize::from(self.byte()?);

                Value::Array(self.list(arity, depth)?)
            }

            LARGE_TUPLE => {
                let arity = self.u32()?;

                Value::Array(self.list(arity, depth)?)
            }

            NIL => Value::Array(Vec::new()),

            STRING => {
                let length = self.u16()?;

                Value::Array(
                    self.take(length)?
                        .iter()
                        .map(|byte| Value::Number((*byte).into()))
                        .collect(),
                )
            }

            LIST => {
                let length = self.u32()?;
                let items = self.list(length, depth)?;

                if self.byte()? != NIL {
                    return Err(EtfError::ImproperList);
                }

                Value::Array(items)
            }

            BINARY => {
                let length = self.u32()?;

                Value::String(self.text(length)?)
            }

            SMALL_BIG => {
                let digits = usize::from(self.byte()?);

                self.big(digits)?
            }

            LARGE_BIG => {
                let digits = self.u32()?;

                self.big(digits)?
            }

            MAP => {
                let arity = self.u32()?;
                let mut object = Map::new();

                for _ in 0..arity {
                    let key = self.key()?;
                    let value = self.term(depth + 1)?;

                    object.insert(key, value);
                }

                Value::Object(object)
            }

            other => return Err(EtfError::UnsupportedTag { tag: other }),
        })
    }
}

pub fn decode_etf(bytes: &[u8]) -> Result<(Value, EtfKeys), EtfError> {
    let mut reader = Reader {
        bytes,
        at: 0,
        keys: None,
    };

    if reader.byte()? != VERSION {
        return Err(EtfError::BadVersion);
    }

    let value = reader.term(0)?;
    let rest = bytes.len() - reader.at;

    if rest > 0 {
        return Err(EtfError::TrailingBytes { count: rest });
    }

    Ok((value, reader.keys.unwrap_or(EtfKeys::Atom)))
}

fn write_length(output: &mut Vec<u8>, length: usize) {
    let length = u32::try_from(length).expect("gateway payloads stay below 4 GiB");

    output.extend_from_slice(&length.to_be_bytes());
}

fn write_atom(output: &mut Vec<u8>, name: &str) {
    match u8::try_from(name.len()) {
        Ok(length) => {
            output.push(SMALL_ATOM_UTF8);
            output.push(length);
        }

        Err(_) => {
            let length = u16::try_from(name.len()).expect("atoms stay below 64 KiB");

            output.push(ATOM_UTF8);
            output.extend_from_slice(&length.to_be_bytes());
        }
    }

    output.extend_from_slice(name.as_bytes());
}

fn write_binary(output: &mut Vec<u8>, text: &str) {
    output.push(BINARY);
    write_length(output, text.len());
    output.extend_from_slice(text.as_bytes());
}

fn write_big(output: &mut Vec<u8>, negative: bool, magnitude: u64) {
    let bytes = magnitude.to_le_bytes();
    let digits = bytes.len() - bytes.iter().rev().take_while(|byte| **byte == 0).count();

    output.push(SMALL_BIG);
    output.push(u8::try_from(digits).expect("a u64 has at most 8 digits"));
    output.push(u8::from(negative));
    output.extend_from_slice(&bytes[..digits]);
}

fn write_number(output: &mut Vec<u8>, number: &Number) {
    if let Some(value) = number.as_u64() {
        match (u8::try_from(value), i32::try_from(value)) {
            (Ok(small), _) => output.extend_from_slice(&[SMALL_INTEGER, small]),

            (_, Ok(value)) => {
                output.push(INTEGER);
                output.extend_from_slice(&value.to_be_bytes());
            }

            _ => write_big(output, false, value),
        }
    } else if let Some(value) = number.as_i64() {
        match i32::try_from(value) {
            Ok(value) => {
                output.push(INTEGER);
                output.extend_from_slice(&value.to_be_bytes());
            }

            Err(_) => write_big(output, true, value.unsigned_abs()),
        }
    } else {
        output.push(NEW_FLOAT);
        output.extend_from_slice(&number.as_f64().unwrap_or_default().to_be_bytes());
    }
}

fn write_term(output: &mut Vec<u8>, value: &Value, keys: EtfKeys) {
    match value {
        Value::Null => write_atom(output, "nil"),
        Value::Bool(flag) => write_atom(output, if *flag { "true" } else { "false" }),
        Value::Number(number) => write_number(output, number),
        Value::String(text) => write_binary(output, text),
        Value::Array(items) if items.is_empty() => output.push(NIL),

        Value::Array(items) => {
            output.push(LIST);
            write_length(output, items.len());

            for item in items {
                write_term(output, item, keys);
            }

            output.push(NIL);
        }

        Value::Object(object) => {
            output.push(MAP);
            write_length(output, object.len());

            for (key, item) in object {
                match keys {
                    EtfKeys::Atom => write_atom(output, key),
                    EtfKeys::Binary => write_binary(output, key),
                }

                write_term(output, item, keys);
            }
        }
    }
}

pub fn encode_etf(value: &Value, keys: EtfKeys) -> Vec<u8> {
    let mut output = vec![VERSION];

    write_term(&mut output, value, keys);
    output
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn values_round_trip_with_either_key_style() {
        let value = json!({
            "op": 0,
            "t": "MESSAGE_CREATE",
            "s": 70_000,
            "d": {
                "id": 1_448_464_298_803_200_000_u64,
                "nonce": -9_000_000_000_i64,
                "content": "héllo",
                "ratio": 0.5,
                "pinned": false,
                "edited_timestamp": null,
                "mentions": [],
                "flags": [1, 256, -3],
            },
        });

        for keys in [EtfKeys::Atom, EtfKeys::Binary] {
            let bytes = encode_etf(&value, keys);

            assert_eq!(decode_etf(&bytes), Ok((value.clone(), keys)));
        }
    }

    #[test]
    fn erlang_shapes_map_onto_json() {
        let bytes = [
            VERSION,
            MAP,
            0,
            0,
            0,
            3,
            SMALL_ATOM,
            1,
            b'a',
            STRING,
            0,
            2,
            104,
            105,
            SMALL_ATOM,
            1,
            b'b',
            SMALL_TUPLE,
            2,
            SMALL_INTEGER,
            1,
            ATOM,
            0,
            4,
            b't',
            b'r',
            b'u',
            b'e',
            SMALL_ATOM,
            1,
            b'c',
            LIST,
            0,
            0,
            0,
            1,
            SMALL_INTEGER,
            7,
            NIL,
        ];

        assert_eq!(
            decode_etf(&bytes),
            Ok((
                json!({ "a": [104, 105], "b": [1, true], "c": [7] }),
                EtfKeys::Atom
            ))
        );
    }

    #[test]
    fn malformed_payloads_are_refused() {
        assert_eq!(decode_etf(&[]), Err(EtfError::Truncated));
        assert_eq!(decode_etf(&[130, NIL]), Err(EtfError::BadVersion));
        assert_eq!(
            decode_etf(&[VERSION, BINARY, 0, 0, 0, 9, b'x']),
            Err(EtfError::Truncated)
        );
        assert_eq!(
            decode_etf(&[VERSION, NIL, NIL]),
            Err(EtfError::TrailingBytes { count: 1 })
        );
        assert_eq!(
            decode_etf(&[VERSION, 80, 0]),
            Err(EtfError::UnsupportedTag { tag: 80 })
        );
        assert_eq!(
            decode_etf(&[VERSION, SMALL_BIG, 9, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
            Err(EtfError::IntegerTooLarge { bytes: 9 })
        );
        assert_eq!(
            decode_etf(&[VERSION, LIST, 0, 0, 0, 1, NIL, SMALL_INTEGER, 1]),
            Err(EtfError::ImproperList)
        );
        assert_eq!(
            decode_etf(&[VERSION, MAP, 0, 0, 0, 1, SMALL_INTEGER, 1, NIL]),
            Err(EtfError::UnsupportedKey { tag: SMALL_INTEGER })
        );
        assert_eq!(
            decode_etf(&[VERSION, BINARY, 0, 0, 0, 1, 0xff]),
            Err(EtfError::NotUtf8)
        );

        let mut deep = vec![VERSION];

        deep.extend(std::iter::repeat_n([LIST, 0, 0, 0, 1], MAX_DEPTH + 2).flatten());

        assert_eq!(decode_etf(&deep), Err(EtfError::TooDeep));
    }
}
