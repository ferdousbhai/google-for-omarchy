//! The protobuf wire format, read and written without a schema.
//!
//! Google publishes no schema for the phone app's messages, so nothing here
//! knows field names: a message is a list of numbered fields, each a varint,
//! a 32-bit or 64-bit value, or a run of bytes (a string, or another
//! message). The caller says which it expects by the path it walks.

/// One field's value as it is on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value<'a> {
    Varint(u64),
    Fixed64(u64),
    /// A string, bytes, or an embedded message.
    Bytes(&'a [u8]),
    Fixed32(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field<'a> {
    pub number: u32,
    pub value: Value<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("malformed protobuf: {0}")]
pub struct Malformed(pub &'static str);

fn read_varint(buf: &[u8], at: &mut usize) -> Result<u64, Malformed> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *buf.get(*at).ok_or(Malformed("a varint runs past the end"))?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(Malformed("a varint is longer than ten bytes"))
}

fn take<'a>(buf: &'a [u8], at: &mut usize, len: usize) -> Result<&'a [u8], Malformed> {
    let end = at
        .checked_add(len)
        .filter(|end| *end <= buf.len())
        .ok_or(Malformed("a field runs past the end"))?;
    let bytes = &buf[*at..end];
    *at = end;
    Ok(bytes)
}

/// The fields of one message, in the order they were sent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Message<'a> {
    fields: Vec<Field<'a>>,
}

impl<'a> Message<'a> {
    pub fn parse(buf: &'a [u8]) -> Result<Message<'a>, Malformed> {
        let mut fields = Vec::new();
        let mut at = 0;
        while at < buf.len() {
            let key = read_varint(buf, &mut at)?;
            let number = u32::try_from(key >> 3).map_err(|_| Malformed("a field number is too large"))?;
            if number == 0 {
                return Err(Malformed("field number 0"));
            }
            let value = match key & 7 {
                0 => Value::Varint(read_varint(buf, &mut at)?),
                1 => Value::Fixed64(u64::from_le_bytes(take(buf, &mut at, 8)?.try_into().expect("8 bytes"))),
                2 => {
                    let len = usize::try_from(read_varint(buf, &mut at)?)
                        .map_err(|_| Malformed("a field runs past the end"))?;
                    Value::Bytes(take(buf, &mut at, len)?)
                }
                5 => Value::Fixed32(u32::from_le_bytes(take(buf, &mut at, 4)?.try_into().expect("4 bytes"))),
                // Groups (3 and 4) left the format long ago.
                _ => return Err(Malformed("an unknown wire type")),
            };
            fields.push(Field { number, value });
        }
        Ok(Message { fields })
    }

    pub fn fields(&self) -> &[Field<'a>] {
        &self.fields
    }

    pub fn has(&self, number: u32) -> bool {
        self.fields.iter().any(|f| f.number == number)
    }

    /// Every value of a repeated field.
    pub fn all(&self, number: u32) -> impl Iterator<Item = Value<'a>> + '_ {
        self.fields.iter().filter(move |f| f.number == number).map(|f| f.value)
    }

    /// The first value of a field.
    pub fn get(&self, number: u32) -> Option<Value<'a>> {
        self.all(number).next()
    }

    /// A number, however it was sent. A negative varint arrives as its
    /// 64-bit two's complement, so the cast gives it back.
    pub fn int(&self, number: u32) -> Option<i64> {
        match self.get(number)? {
            Value::Varint(v) | Value::Fixed64(v) => Some(v as i64),
            Value::Fixed32(v) => Some(i64::from(v)),
            Value::Bytes(_) => None,
        }
    }

    pub fn bytes(&self, number: u32) -> Option<&'a [u8]> {
        match self.get(number)? {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }

    /// A string field; bytes that are not UTF-8 are replaced, not refused.
    pub fn string(&self, number: u32) -> Option<String> {
        self.bytes(number).map(|b| String::from_utf8_lossy(b).into_owned())
    }

    /// An embedded message: `None` when the field is absent or is not one.
    pub fn message(&self, number: u32) -> Option<Message<'a>> {
        Message::parse(self.bytes(number)?).ok()
    }

    /// Every embedded message of a repeated field.
    pub fn messages(&self, number: u32) -> Vec<Message<'a>> {
        self.all(number)
            .filter_map(|v| match v {
                Value::Bytes(b) => Message::parse(b).ok(),
                _ => None,
            })
            .collect()
    }

    /// The message reached by following `path` through embedded messages.
    pub fn at(&self, path: &[u32]) -> Option<Message<'a>> {
        let (first, rest) = path.split_first()?;
        let mut message = self.message(*first)?;
        for number in rest {
            message = message.message(*number)?;
        }
        Some(message)
    }
}

/// Builds a message field by field.
#[derive(Debug, Default)]
pub struct Writer(Vec<u8>);

impl Writer {
    fn raw_varint(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.0.push(value as u8 | 0x80);
            value >>= 7;
        }
        self.0.push(value as u8);
    }

    fn key(&mut self, number: u32, wire_type: u64) {
        self.raw_varint(u64::from(number) << 3 | wire_type);
    }

    pub fn varint(&mut self, number: u32, value: u64) -> &mut Self {
        self.key(number, 0);
        self.raw_varint(value);
        self
    }

    pub fn fixed64(&mut self, number: u32, value: u64) -> &mut Self {
        self.key(number, 1);
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn fixed32(&mut self, number: u32, value: u32) -> &mut Self {
        self.key(number, 5);
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn bytes(&mut self, number: u32, value: &[u8]) -> &mut Self {
        self.key(number, 2);
        self.raw_varint(value.len() as u64);
        self.0.extend_from_slice(value);
        self
    }

    pub fn string(&mut self, number: u32, value: &str) -> &mut Self {
        self.bytes(number, value.as_bytes())
    }

    /// An embedded message, written by `build`.
    pub fn message(&mut self, number: u32, build: impl FnOnce(&mut Writer)) -> &mut Self {
        let mut inner = Writer::default();
        build(&mut inner);
        self.bytes(number, &inner.0)
    }

    /// A field as it was read.
    pub fn field(&mut self, field: &Field) -> &mut Self {
        match field.value {
            Value::Varint(v) => self.varint(field.number, v),
            Value::Fixed64(v) => self.fixed64(field.number, v),
            Value::Bytes(b) => self.bytes(field.number, b),
            Value::Fixed32(v) => self.fixed32(field.number, v),
        }
    }

    pub fn finish(self) -> Vec<u8> {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_take_one_to_ten_bytes() {
        for (value, encoded) in [
            (0u64, vec![0x08, 0x00]),
            (1, vec![0x08, 0x01]),
            (127, vec![0x08, 0x7f]),
            (128, vec![0x08, 0x80, 0x01]),
            (300, vec![0x08, 0xac, 0x02]),
            (
                u64::MAX,
                vec![0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01],
            ),
        ] {
            let mut w = Writer::default();
            w.varint(1, value);
            let bytes = w.finish();
            assert_eq!(bytes, encoded, "{value}");
            assert_eq!(Message::parse(&bytes).unwrap().get(1), Some(Value::Varint(value)));
        }
    }

    #[test]
    fn a_negative_number_comes_back_negative() {
        let mut w = Writer::default();
        w.varint(8, -18_000_000i64 as u64);
        let bytes = w.finish();
        assert_eq!(bytes.len(), 11);
        assert_eq!(Message::parse(&bytes).unwrap().int(8), Some(-18_000_000));
    }

    #[test]
    fn every_wire_type_round_trips_in_order() {
        let mut w = Writer::default();
        w.varint(1, 150)
            .fixed64(2, 0x0102_0304_0506_0708)
            .string(3, "testing")
            .fixed32(4, 0xdead_beef)
            .message(5, |m| {
                m.varint(1, 2).string(2, "inner");
            })
            // A field number that needs a two-byte key.
            .varint(169_945_741, 7);
        let bytes = w.finish();
        // The documented encodings of the first three.
        assert_eq!(&bytes[..3], [0x08, 0x96, 0x01]);
        assert_eq!(&bytes[3..12], [0x11, 8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(&bytes[12..21], [0x1a, 7, b't', b'e', b's', b't', b'i', b'n', b'g']);

        let m = Message::parse(&bytes).unwrap();
        let numbers: Vec<u32> = m.fields().iter().map(|f| f.number).collect();
        assert_eq!(numbers, [1, 2, 3, 4, 5, 169_945_741]);
        assert_eq!(m.int(1), Some(150));
        assert_eq!(m.get(2), Some(Value::Fixed64(0x0102_0304_0506_0708)));
        assert_eq!(m.string(3).as_deref(), Some("testing"));
        assert_eq!(m.get(4), Some(Value::Fixed32(0xdead_beef)));
        assert_eq!(m.int(4), Some(0xdead_beef));
        let inner = m.message(5).unwrap();
        assert_eq!((inner.int(1), inner.string(2).as_deref()), (Some(2), Some("inner")));
        assert_eq!(m.int(169_945_741), Some(7));

        // Written back field by field, the bytes are the same.
        let mut again = Writer::default();
        for f in m.fields() {
            again.field(f);
        }
        assert_eq!(again.finish(), bytes);
    }

    #[test]
    fn repeated_fields_and_paths() {
        let mut w = Writer::default();
        w.message(1, |a| {
            a.message(2, |b| {
                b.string(4, "one");
            })
            .message(2, |b| {
                b.string(4, "two");
            })
            .varint(7, 2);
        });
        let bytes = w.finish();
        let m = Message::parse(&bytes).unwrap();
        let names: Vec<_> = m
            .message(1)
            .unwrap()
            .messages(2)
            .iter()
            .map(|b| b.string(4).unwrap())
            .collect();
        assert_eq!(names, ["one", "two"]);
        assert_eq!(m.at(&[1, 2]).unwrap().string(4).as_deref(), Some("one"));
        assert!(m.at(&[1, 3]).is_none());
        assert!(m.at(&[]).is_none());
        // A number where a message was asked for is no message.
        assert!(m.at(&[1, 7]).is_none());
        assert_eq!(m.message(1).unwrap().string(7), None);
        assert!(m.message(1).unwrap().has(7) && !m.has(7));
    }

    #[test]
    fn an_empty_message_has_no_fields() {
        assert!(Message::parse(&[]).unwrap().fields().is_empty());
        let mut w = Writer::default();
        w.message(3, |_| {});
        assert_eq!(w.finish(), [0x1a, 0x00]);
    }

    #[test]
    fn truncated_and_unknown_input_is_refused() {
        // A varint with no last byte, a length past the end, half a fixed32,
        // a group, field 0, an eleven-byte varint.
        for bad in [
            &[0x08, 0x80][..],
            &[0x0a, 0x05, 1, 2],
            &[0x0d, 1, 2],
            &[0x0b],
            &[0x00, 0x00],
            &[0x08, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01],
            &[0x0a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01],
        ] {
            assert!(Message::parse(bad).is_err(), "{bad:?}");
        }
    }
}
