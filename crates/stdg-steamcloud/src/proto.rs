//! Protobuf by hand: the few Steam messages used, without generated code.

use crate::Error;

/// A message being built.
#[derive(Debug, Default)]
pub(crate) struct Writer(Vec<u8>);

impl Writer {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn key(&mut self, num: u32, wire: u8) {
        put_varint(&mut self.0, u64::from(num) << 3 | u64::from(wire));
    }

    /// An integer or bool field.
    pub(crate) fn varint(mut self, num: u32, value: u64) -> Self {
        self.key(num, 0);
        put_varint(&mut self.0, value);
        self
    }

    pub(crate) fn fixed64(mut self, num: u32, value: u64) -> Self {
        self.key(num, 1);
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    /// A bytes, string or nested message field.
    pub(crate) fn bytes(mut self, num: u32, value: &[u8]) -> Self {
        self.key(num, 2);
        put_varint(&mut self.0, value.len() as u64);
        self.0.extend_from_slice(value);
        self
    }

    pub(crate) fn string(self, num: u32, value: &str) -> Self {
        self.bytes(num, value.as_bytes())
    }

    pub(crate) fn finish(self) -> Vec<u8> {
        self.0
    }
}

fn put_varint(out: &mut Vec<u8>, mut n: u64) {
    loop {
        let byte = (n & 0x7F) as u8;
        n >>= 7;
        if n == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Int(u64),
    Bytes(Vec<u8>),
}

/// A parsed message: its fields in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Message(Vec<(u32, Value)>);

impl Message {
    pub(crate) fn parse(buf: &[u8]) -> Result<Self, Error> {
        let bad = || Error::Protocol("truncated protobuf message".to_string());
        let mut fields = Vec::new();
        let mut i = 0;
        let varint = |i: &mut usize| -> Result<u64, Error> {
            let mut n = 0u64;
            for shift in (0..64).step_by(7) {
                let byte = *buf.get(*i).ok_or_else(bad)?;
                *i += 1;
                n |= u64::from(byte & 0x7F) << shift;
                if byte & 0x80 == 0 {
                    return Ok(n);
                }
            }
            Err(bad())
        };
        while i < buf.len() {
            let key = varint(&mut i)?;
            let num = u32::try_from(key >> 3).map_err(|_| bad())?;
            let value = match key & 7 {
                0 => Value::Int(varint(&mut i)?),
                1 => {
                    let b = buf.get(i..i + 8).ok_or_else(bad)?;
                    i += 8;
                    Value::Int(u64::from_le_bytes(b.try_into().map_err(|_| bad())?))
                }
                5 => {
                    let b = buf.get(i..i + 4).ok_or_else(bad)?;
                    i += 4;
                    Value::Int(u64::from(u32::from_le_bytes(
                        b.try_into().map_err(|_| bad())?,
                    )))
                }
                2 => {
                    let size = usize::try_from(varint(&mut i)?).map_err(|_| bad())?;
                    let b = buf.get(i..i + size).ok_or_else(bad)?;
                    i += size;
                    Value::Bytes(b.to_vec())
                }
                wire => return Err(Error::Protocol(format!("protobuf wire type {wire}"))),
            };
            fields.push((num, value));
        }
        Ok(Self(fields))
    }

    pub(crate) fn int(&self, num: u32) -> Option<u64> {
        self.0.iter().find_map(|(n, v)| match v {
            Value::Int(x) if *n == num => Some(*x),
            _ => None,
        })
    }

    pub(crate) fn bytes(&self, num: u32) -> Option<&[u8]> {
        self.all_bytes(num).next()
    }

    pub(crate) fn all_bytes(&self, num: u32) -> impl Iterator<Item = &[u8]> {
        self.0.iter().filter_map(move |(n, v)| match v {
            Value::Bytes(b) if *n == num => Some(b.as_slice()),
            _ => None,
        })
    }

    pub(crate) fn string(&self, num: u32) -> String {
        self.bytes(num)
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    }

    /// The nested messages of a repeated field.
    pub(crate) fn messages(&self, num: u32) -> Result<Vec<Message>, Error> {
        self.all_bytes(num).map(Message::parse).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_round_trip() {
        let inner = Writer::new().string(1, "a").finish();
        let buf = Writer::new()
            .varint(1, 300)
            .fixed64(2, 76_561_197_960_265_728)
            .string(3, "Cloud.X#1")
            .bytes(4, &inner)
            .bytes(4, &inner)
            .finish();
        let m = Message::parse(&buf).expect("parse");
        assert_eq!(m.int(1), Some(300));
        assert_eq!(m.int(2), Some(76_561_197_960_265_728));
        assert_eq!(m.string(3), "Cloud.X#1");
        assert_eq!(m.int(9), None);
        let nested = m.messages(4).expect("nested");
        assert_eq!(nested.len(), 2);
        assert_eq!(nested[0].string(1), "a");
        assert!(Message::parse(&[0x0a, 5, 1]).is_err());
    }
}
