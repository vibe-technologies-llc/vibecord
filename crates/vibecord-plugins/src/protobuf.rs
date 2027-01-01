const VARINT: u64 = 0;
const FIXED64: u64 = 1;
const LENGTH_DELIMITED: u64 = 2;
const FIXED32: u64 = 5;
const WIRE_TYPE_BITS: u32 = 3;
const WIRE_TYPE_MASK: u64 = 7;
const CONTINUATION: u8 = 0x80;
const PAYLOAD_MASK: u8 = 0x7f;

pub enum Value<'a> {
    Number(u64),
    Bytes(&'a [u8]),
    Fixed,
}

pub struct Field<'a> {
    pub number: u64,
    pub value: Value<'a>,
    pub encoded: &'a [u8],
}

fn varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;

    for shift in (0..u64::BITS).step_by(7) {
        let (&byte, rest) = bytes.split_first()?;

        *bytes = rest;
        value |= u64::from(byte & PAYLOAD_MASK) << shift;

        if byte < CONTINUATION {
            return Some(value);
        }
    }

    None
}

fn take<'a>(bytes: &mut &'a [u8], length: usize) -> Option<&'a [u8]> {
    let (taken, rest) = bytes.split_at_checked(length)?;

    *bytes = rest;

    Some(taken)
}

fn field<'a>(bytes: &mut &'a [u8]) -> Option<Field<'a>> {
    let start = *bytes;
    let key = varint(bytes)?;

    let value = match key & WIRE_TYPE_MASK {
        VARINT => Value::Number(varint(bytes)?),
        FIXED64 => take(bytes, 8).map(|_| Value::Fixed)?,

        LENGTH_DELIMITED => {
            let length = usize::try_from(varint(bytes)?).ok()?;

            Value::Bytes(take(bytes, length)?)
        }

        FIXED32 => take(bytes, 4).map(|_| Value::Fixed)?,
        _ => return None,
    };

    Some(Field {
        number: key >> WIRE_TYPE_BITS,
        value,
        encoded: &start[..start.len() - bytes.len()],
    })
}

pub fn fields(mut bytes: &[u8]) -> Option<Vec<Field<'_>>> {
    let mut found = Vec::new();

    while !bytes.is_empty() {
        found.push(field(&mut bytes)?);
    }

    Some(found)
}

#[derive(Default)]
pub struct Writer(Vec<u8>);

impl Writer {
    fn varint(&mut self, mut value: u64) {
        while value > u64::from(PAYLOAD_MASK) {
            self.0.push((value as u8 & PAYLOAD_MASK) | CONTINUATION);
            value >>= 7;
        }

        self.0.push(value as u8);
    }

    fn key(&mut self, number: u64, wire_type: u64) {
        self.varint((number << WIRE_TYPE_BITS) | wire_type);
    }

    pub fn copy(&mut self, field: &Field<'_>) {
        self.0.extend_from_slice(field.encoded);
    }

    pub fn bytes(&mut self, number: u64, value: &[u8]) {
        self.key(number, LENGTH_DELIMITED);
        self.varint(value.len() as u64);
        self.0.extend_from_slice(value);
    }

    pub fn fixed64(&mut self, number: u64, value: u64) {
        self.key(number, FIXED64);
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    pub fn finish(self) -> Vec<u8> {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_fields_are_read_back_with_their_encoding() {
        let long = [7; 200];
        let mut writer = Writer::default();

        writer.bytes(300, &long);
        writer.fixed64(2, 0x0102_0304_0506_0708);

        let written = writer.finish();
        let read = fields(&written).unwrap();

        assert_eq!(&written[..4], [0xe2, 0x12, 0xc8, 0x01]);
        assert_eq!(read.len(), 2);
        assert_eq!(read[0].number, 300);
        assert!(matches!(read[0].value, Value::Bytes(bytes) if bytes == long));
        assert_eq!(read[1].encoded, [0x11, 8, 7, 6, 5, 4, 3, 2, 1]);
    }

    #[test]
    fn truncated_and_group_fields_are_refused() {
        for broken in [
            &[0x08][..],
            &[0x11, 1, 2],
            &[0x12, 5, 1],
            &[0x1d, 1],
            &[0x0b],
            &[0x0c],
        ] {
            assert!(fields(broken).is_none(), "{broken:?}");
        }
    }
}
