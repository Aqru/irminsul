//! A protobuf message without its schema, with the decimal numbers that `live` has no use for.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value<'a> {
    Varint(u64),
    Float(f32),
    Bytes(&'a [u8]),
    Fixed64,
}

/// Checked to be a message; a copy is only a reference.
#[derive(Clone, Copy, Debug)]
pub struct Message<'a>(&'a [u8]);

impl<'a> Message<'a> {
    pub fn new(bytes: &'a [u8]) -> Option<Self> {
        let mut rest = bytes;
        while !rest.is_empty() {
            next(&mut rest)?;
        }
        Some(Self(bytes))
    }

    pub fn fields(self) -> impl Iterator<Item = (u32, Value<'a>)> {
        let mut rest = self.0;
        std::iter::from_fn(move || next(&mut rest))
    }

    fn values(self, field: u32) -> impl Iterator<Item = Value<'a>> {
        self.fields()
            .filter(move |(number, _)| *number == field)
            .map(|(_, value)| value)
    }

    pub fn int(self, field: u32) -> Option<u64> {
        self.values(field).find_map(|value| match value {
            Value::Varint(value) => Some(value),
            _ => None,
        })
    }

    /// A list of numbers, packed or not.
    pub fn ints(self, field: u32) -> impl Iterator<Item = u64> {
        self.values(field).flat_map(|value| match value {
            Value::Varint(value) => vec![value],
            Value::Bytes(mut bytes) => {
                let list = std::iter::from_fn(|| (!bytes.is_empty()).then(|| varint(&mut bytes)));
                list.collect::<Option<Vec<_>>>().unwrap_or_default()
            }
            _ => Vec::new(),
        })
    }

    /// Never NaN or infinite: a sum with one of them is lost.
    pub fn float(self, field: u32) -> Option<f32> {
        self.values(field).find_map(|value| match value {
            Value::Float(value) if value.is_finite() => Some(value),
            _ => None,
        })
    }

    pub fn messages(self, field: u32) -> impl Iterator<Item = Message<'a>> {
        self.values(field).filter_map(|value| match value {
            Value::Bytes(bytes) => Message::new(bytes),
            _ => None,
        })
    }

    pub fn message(self, field: u32) -> Option<Message<'a>> {
        self.messages(field).next()
    }
}

fn varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes.split_first()?;
        *bytes = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    let (head, rest) = bytes.split_at_checked(len)?;
    *bytes = rest;
    Some(head)
}

fn next<'a>(bytes: &mut &'a [u8]) -> Option<(u32, Value<'a>)> {
    let key = varint(bytes)?;
    let number = u32::try_from(key >> 3).ok().filter(|&n| n != 0)?;
    let value = match key & 7 {
        0 => Value::Varint(varint(bytes)?),
        1 => take(bytes, 8).map(|_| Value::Fixed64)?,
        2 => {
            let len = usize::try_from(varint(bytes)?).ok()?;
            Value::Bytes(take(bytes, len)?)
        }
        5 => Value::Float(f32::from_le_bytes(take(bytes, 4)?.try_into().ok()?)),
        _ => return None,
    };
    Some((number, value))
}
