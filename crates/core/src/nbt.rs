//! Uncompressed NBT, the format of `servers.dat`. Unknown tags are kept as typed values and compounds keep their
//! original order, so editing one server doesn't rearrange or drop anything else.

use anyhow::{Result, bail};

pub mod tag {
    pub const END: u8 = 0;
    pub const BYTE: u8 = 1;
    pub const SHORT: u8 = 2;
    pub const INT: u8 = 3;
    pub const LONG: u8 = 4;
    pub const FLOAT: u8 = 5;
    pub const DOUBLE: u8 = 6;
    pub const BYTE_ARRAY: u8 = 7;
    pub const STRING: u8 = 8;
    pub const LIST: u8 = 9;
    pub const COMPOUND: u8 = 10;
    pub const INT_ARRAY: u8 = 11;
    pub const LONG_ARRAY: u8 = 12;
}

pub type Compound = Vec<(Vec<u8>, Tag)>;

#[derive(Debug, Clone, PartialEq)]
pub enum Tag {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    /// Float bits, so even unusual NaN values survive a round trip.
    Float(u32),
    /// Double bits, for the same reason.
    Double(u64),
    ByteArray(Vec<u8>),
    /// Java's modified UTF-8 bytes. Keeping them raw preserves strings exactly even when they are malformed.
    String(Vec<u8>),
    List { element: u8, items: Vec<Tag> },
    Compound(Compound),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}

impl Tag {
    pub fn type_id(&self) -> u8 {
        match self {
            Tag::Byte(_) => tag::BYTE,
            Tag::Short(_) => tag::SHORT,
            Tag::Int(_) => tag::INT,
            Tag::Long(_) => tag::LONG,
            Tag::Float(_) => tag::FLOAT,
            Tag::Double(_) => tag::DOUBLE,
            Tag::ByteArray(_) => tag::BYTE_ARRAY,
            Tag::String(_) => tag::STRING,
            Tag::List { .. } => tag::LIST,
            Tag::Compound(_) => tag::COMPOUND,
            Tag::IntArray(_) => tag::INT_ARRAY,
            Tag::LongArray(_) => tag::LONG_ARRAY,
        }
    }

    pub fn as_string(&self) -> Option<String> {
        match self {
            Tag::String(bytes) => Some(mutf8_decode(bytes)),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Tag::Byte(v) => Some(*v != 0),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    pub name: Vec<u8>,
    pub root: Compound,
}

impl Document {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader { bytes, pos: 0 };
        if r.u8()? != tag::COMPOUND {
            bail!("NBT root isn't a compound");
        }
        let name = r.string()?;
        let root = compound(&mut r, 0)?;
        if r.pos != bytes.len() {
            bail!("{} trailing bytes after the NBT document", bytes.len() - r.pos);
        }
        Ok(Self { name, root })
    }

    pub fn write(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        out.push(tag::COMPOUND);
        write_string(&mut out, &self.name)?;
        write_compound(&mut out, &self.root)?;
        Ok(out)
    }
}

pub fn get<'a>(compound: &'a Compound, key: &str) -> Option<&'a Tag> {
    compound.iter().find(|(name, _)| name == key.as_bytes()).map(|(_, tag)| tag)
}

fn get_mut<'a>(compound: &'a mut Compound, key: &str) -> Option<&'a mut Tag> {
    compound.iter_mut().find(|(name, _)| name == key.as_bytes()).map(|(_, tag)| tag)
}

/// Replaces a string tag in place (keeping its position), or appends it when missing.
pub fn set_string(compound: &mut Compound, key: &str, value: &str) {
    let tag = Tag::String(mutf8_encode(value));
    match get_mut(compound, key) {
        Some(slot) => *slot = tag,
        None => compound.push((key.as_bytes().to_vec(), tag)),
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.pos + n > self.bytes.len() {
            bail!("truncated NBT");
        }
        let out = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn i8(&mut self) -> Result<i8> {
        Ok(self.u8()? as i8)
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().expect("two bytes")))
    }

    fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_be_bytes(self.take(2)?.try_into().expect("two bytes")))
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(self.take(4)?.try_into().expect("four bytes")))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().expect("four bytes")))
    }

    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_be_bytes(self.take(8)?.try_into().expect("eight bytes")))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().expect("eight bytes")))
    }

    fn string(&mut self) -> Result<Vec<u8>> {
        let len = self.u16()? as usize;
        Ok(self.take(len)?.to_vec())
    }

    fn len(&mut self) -> Result<usize> {
        let len = self.i32()?;
        if len < 0 {
            return Ok(0);
        }
        if len > 1_000_000 {
            bail!("unreasonable NBT length {len}");
        }
        Ok(len as usize)
    }
}

fn payload(r: &mut Reader, id: u8, depth: usize) -> Result<Tag> {
    if depth > 64 {
        bail!("NBT nested too deeply");
    }
    Ok(match id {
        tag::BYTE => Tag::Byte(r.i8()?),
        tag::SHORT => Tag::Short(r.i16()?),
        tag::INT => Tag::Int(r.i32()?),
        tag::LONG => Tag::Long(r.i64()?),
        tag::FLOAT => Tag::Float(r.u32()?),
        tag::DOUBLE => Tag::Double(r.u64()?),
        tag::BYTE_ARRAY => {
            let len = r.len()?;
            Tag::ByteArray(r.take(len)?.to_vec())
        }
        tag::STRING => Tag::String(r.string()?),
        tag::LIST => {
            let element = r.u8()?;
            let len = r.len()?;
            if len > 0 && element == tag::END {
                bail!("NBT list with end element type isn't empty");
            }
            let mut items = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                items.push(payload(r, element, depth + 1)?);
            }
            Tag::List { element, items }
        }
        tag::COMPOUND => Tag::Compound(compound(r, depth + 1)?),
        tag::INT_ARRAY => {
            let len = r.len()?;
            let mut values = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                values.push(r.i32()?);
            }
            Tag::IntArray(values)
        }
        tag::LONG_ARRAY => {
            let len = r.len()?;
            let mut values = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                values.push(r.i64()?);
            }
            Tag::LongArray(values)
        }
        _ => bail!("unknown NBT tag type {id}"),
    })
}

fn compound(r: &mut Reader, depth: usize) -> Result<Compound> {
    let mut out = Vec::new();
    loop {
        let id = r.u8()?;
        if id == tag::END {
            return Ok(out);
        }
        let name = r.string()?;
        out.push((name, payload(r, id, depth)?));
    }
}

fn write_len(out: &mut Vec<u8>, len: usize) -> Result<()> {
    let len = i32::try_from(len).map_err(|_| anyhow::anyhow!("NBT array is too large"))?;
    out.extend_from_slice(&len.to_be_bytes());
    Ok(())
}

fn write_string(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    let len = u16::try_from(bytes.len()).map_err(|_| anyhow::anyhow!("NBT string is too long"))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn write_payload(out: &mut Vec<u8>, value: &Tag) -> Result<()> {
    match value {
        Tag::Byte(v) => out.push(*v as u8),
        Tag::Short(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::Int(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::Long(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::Float(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::Double(v) => out.extend_from_slice(&v.to_be_bytes()),
        Tag::ByteArray(bytes) => {
            write_len(out, bytes.len())?;
            out.extend_from_slice(bytes);
        }
        Tag::String(bytes) => write_string(out, bytes)?,
        Tag::List { element, items } => {
            if items.iter().any(|item| item.type_id() != *element) {
                bail!("mixed NBT list element types");
            }
            out.push(*element);
            write_len(out, items.len())?;
            for item in items {
                write_payload(out, item)?;
            }
        }
        Tag::Compound(entries) => write_compound(out, entries)?,
        Tag::IntArray(values) => {
            write_len(out, values.len())?;
            for v in values {
                out.extend_from_slice(&v.to_be_bytes());
            }
        }
        Tag::LongArray(values) => {
            write_len(out, values.len())?;
            for v in values {
                out.extend_from_slice(&v.to_be_bytes());
            }
        }
    }
    Ok(())
}

fn write_compound(out: &mut Vec<u8>, entries: &Compound) -> Result<()> {
    for (name, value) in entries {
        out.push(value.type_id());
        write_string(out, name)?;
        write_payload(out, value)?;
    }
    out.push(tag::END);
    Ok(())
}

/// Java's modified UTF-8: NUL is two bytes and supplementary characters are encoded as UTF-16 surrogates.
pub fn mutf8_encode(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\0' {
            out.extend_from_slice(&[0xC0, 0x80]);
        } else if (ch as u32) <= 0xFFFF {
            let mut buf = [0; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        } else {
            let v = ch as u32 - 0x1_0000;
            for unit in [0xD800 + (v >> 10) as u16, 0xDC00 + (v as u16 & 0x3FF)] {
                out.extend_from_slice(&[0xE0 | (unit >> 12) as u8, 0x80 | ((unit >> 6) & 0x3F) as u8, 0x80 | (unit & 0x3F) as u8]);
            }
        }
    }
    out
}

/// Lossily decodes modified UTF-8 for display. The raw bytes are what round-trip; this is only for reading fields.
pub fn mutf8_decode(bytes: &[u8]) -> String {
    fn push_utf16(units: &mut Vec<u16>, cp: u32) {
        if cp <= 0xFFFF {
            units.push(cp as u16);
        } else {
            let v = cp - 0x1_0000;
            units.push(0xD800 + (v >> 10) as u16);
            units.push(0xDC00 + (v as u16 & 0x3FF));
        }
    }

    let mut units = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b & 0x80 == 0 {
            units.push(b as u16);
            i += 1;
        } else if b & 0xE0 == 0xC0 && i + 1 < bytes.len() {
            units.push((((b as u16) & 0x1F) << 6) | ((bytes[i + 1] as u16) & 0x3F));
            i += 2;
        } else if b & 0xF0 == 0xE0 && i + 2 < bytes.len() {
            units.push((((b as u16) & 0x0F) << 12) | (((bytes[i + 1] as u16) & 0x3F) << 6) | ((bytes[i + 2] as u16) & 0x3F));
            i += 3;
        } else if b & 0xF8 == 0xF0 && i + 3 < bytes.len() {
            let cp = (((b as u32) & 0x07) << 18) | (((bytes[i + 1] as u32) & 0x3F) << 12) | (((bytes[i + 2] as u32) & 0x3F) << 6) | ((bytes[i + 3] as u32) & 0x3F);
            push_utf16(&mut units, cp);
            i += 4;
        } else {
            units.push(0xFFFD);
            i += 1;
        }
    }
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_tag_in_order() {
        let inner: Compound = vec![
            (b"z".to_vec(), Tag::Long(-9)),
            (b"a".to_vec(), Tag::String(mutf8_encode("snowman \u{2603} sparkle \u{1f984} nul\0"))),
            (b"bytes".to_vec(), Tag::ByteArray(vec![0, 1, 250])),
        ];
        let root: Compound = vec![
            (b"list".to_vec(), Tag::List { element: tag::COMPOUND, items: vec![Tag::Compound(inner)] }),
            (b"float".to_vec(), Tag::Float(f32::NAN.to_bits())),
            (b"double".to_vec(), Tag::Double(7.25f64.to_bits())),
            (b"ints".to_vec(), Tag::IntArray(vec![1, -2, 3])),
            (b"longs".to_vec(), Tag::LongArray(vec![i64::MIN, 4])),
            (b"empty".to_vec(), Tag::List { element: tag::END, items: vec![] }),
        ];
        let doc = Document { name: b"root".to_vec(), root };
        let bytes = doc.write().unwrap();
        assert_eq!(Document::parse(&bytes).unwrap(), doc);
    }

    #[test]
    fn modified_utf8_handles_nul_and_supplementary_characters() {
        for text in ["ascii", "snowman \u{2603}", "unicorn \u{1f984}", "nul\0here"] {
            assert_eq!(mutf8_decode(&mutf8_encode(text)), text);
        }
    }
}
