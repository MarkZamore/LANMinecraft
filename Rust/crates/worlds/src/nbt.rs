//! Java NBT. Preserve tag order, duplicate names outside edited fields, floating point bit
//! patterns and even isolated UTF-16 surrogate units. Lists are validated but never edited.
use crate::storage::{invalid, limited_read};
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use std::{
    io::{self, Read, Write},
    path::Path,
};
use uuid::Uuid;

const MAX_NBT: u64 = 256 * 1024 * 1024;
const MAX_DEPTH: usize = 128;
const MAX_TAGS: usize = 2_000_000;
pub(crate) const BACKUP: &str = "level.dat.launcher-old";

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tag {
    Value(u8, Vec<u8>),
    Group(Compound),
}
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Compound(pub Vec<(Vec<u8>, Tag)>);
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Nbt {
    pub name: Vec<u8>,
    pub root: Compound,
}

impl Compound {
    pub fn get(&self, name: &str) -> Option<&Tag> {
        self.0
            .iter()
            .find(|(n, _)| n == name.as_bytes())
            .map(|(_, t)| t)
    }
    pub fn get_unique(&self, name: &str) -> io::Result<Option<&Tag>> {
        let mut items = self.0.iter().filter(|(n, _)| n == name.as_bytes());
        let t = items.next().map(|(_, v)| v);
        if items.next().is_some() {
            return Err(invalid(format!("Повторное поле NBT {name}")));
        }
        Ok(t)
    }
    pub fn group(&self, name: &str) -> io::Result<Option<&Compound>> {
        match self.get_unique(name)? {
            Some(Tag::Group(g)) => Ok(Some(g)),
            None => Ok(None),
            _ => Err(invalid(format!("Неверный тип NBT {name}"))),
        }
    }
    pub fn set(&mut self, name: &str, value: Tag) {
        if let Some((_, v)) = self.0.iter_mut().find(|(n, _)| n == name.as_bytes()) {
            *v = value
        } else {
            self.0.push((name.as_bytes().to_vec(), value))
        }
    }
    pub fn remove(&mut self, name: &str) {
        self.0.retain(|(n, _)| n != name.as_bytes())
    }
    pub fn ensure_group(&mut self, name: &str) -> io::Result<&mut Compound> {
        if self.group(name)?.is_none() {
            self.set(name, Tag::Group(Compound::default()))
        }
        match self.0.iter_mut().find(|(n, _)| n == name.as_bytes()) {
            Some((_, Tag::Group(g))) => Ok(g),
            _ => Err(invalid("Повреждённый NBT")),
        }
    }
    pub fn uuid(&self) -> io::Result<Uuid> {
        if let Some(tag) = self.get_unique("UUID")? {
            return tag.as_uuid(false);
        }
        let (Some(Tag::Value(4, hi)), Some(Tag::Value(4, lo))) =
            (self.get_unique("UUIDMost")?, self.get_unique("UUIDLeast")?)
        else {
            return Err(invalid("Нет UUID игрока в NBT"));
        };
        Uuid::from_slice(&[hi.as_slice(), lo.as_slice()].concat())
            .map_err(|_| invalid("Повреждён UUID игрока"))
    }
    fn write(&self, bytes: &mut Vec<u8>) -> io::Result<()> {
        for (name, tag) in &self.0 {
            bytes.push(match tag {
                Tag::Group(_) => 10,
                Tag::Value(id, _) => *id,
            });
            write_string(bytes, name)?;
            match tag {
                Tag::Value(_, v) => bytes.extend_from_slice(v),
                Tag::Group(c) => c.write(bytes)?,
            }
        }
        bytes.push(0);
        Ok(())
    }
}
impl Tag {
    pub fn uuid(id: Uuid) -> Self {
        let mut v = 4u32.to_be_bytes().to_vec();
        v.extend_from_slice(id.as_bytes());
        Self::Value(11, v)
    }
    pub fn as_uuid(&self, allow_text: bool) -> io::Result<Uuid> {
        let id = match self {
            Self::Value(11, v) if v.len() == 20 => Uuid::from_slice(&v[4..]).ok(),
            Self::Value(8, v) if allow_text && v.len() > 2 => std::str::from_utf8(&v[2..])
                .ok()
                .and_then(|s| Uuid::parse_str(s).ok()),
            _ => None,
        };
        id.filter(|v| !v.is_nil())
            .ok_or_else(|| invalid("Некорректный UUID в NBT"))
    }
}
impl Nbt {
    pub fn read(path: &Path) -> io::Result<Self> {
        let raw = limited_read(path, MAX_NBT)?;
        Self::decode(&raw).map_err(|e| invalid(format!("{}: {e}", path.display())))
    }
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let mut raw = Vec::new();
        let input = if bytes.starts_with(&[0x1f, 0x8b]) {
            MultiGzDecoder::new(bytes)
                .take(MAX_NBT + 1)
                .read_to_end(&mut raw)?;
            if raw.len() as u64 > MAX_NBT {
                return Err(invalid("Слишком большой NBT"));
            }
            &raw[..]
        } else {
            bytes
        };
        let mut r = Reader { input, tags: 0 };
        if r.byte()? != 10 {
            return Err(invalid("Корень NBT должен быть составным"));
        }
        let name = r.string()?;
        let root = r.group(0)?;
        if !r.input.is_empty() {
            return Err(invalid("Лишние данные после корня NBT"));
        }
        Ok(Self { name, root })
    }
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        let mut raw = vec![10];
        write_string(&mut raw, &self.name)?;
        self.root.write(&mut raw)?;
        let mut writer = GzEncoder::new(Vec::new(), Compression::default());
        writer.write_all(&raw)?;
        let bytes = writer.finish()?;
        if Self::decode(&bytes)? != *self {
            return Err(invalid("Ошибка проверки NBT перед записью"));
        }
        Ok(bytes)
    }
}
fn write_string(out: &mut Vec<u8>, value: &[u8]) -> io::Result<()> {
    let n = u16::try_from(value.len()).map_err(|_| invalid("Слишком длинная строка NBT"))?;
    out.extend_from_slice(&n.to_be_bytes());
    out.extend_from_slice(value);
    Ok(())
}

struct Reader<'a> {
    input: &'a [u8],
    tags: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let (result, rest) = self
            .input
            .split_at_checked(n)
            .ok_or_else(|| invalid("Данные NBT оборваны"))?;
        self.input = rest;
        Ok(result)
    }
    fn byte(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn count(&mut self) -> io::Result<usize> {
        let v = self.take(4)?;
        usize::try_from(i32::from_be_bytes([v[0], v[1], v[2], v[3]]))
            .map_err(|_| invalid("Отрицательный размер массива NBT"))
    }
    fn string(&mut self) -> io::Result<Vec<u8>> {
        let n = self.take(2)?;
        let data = self.take(u16::from_be_bytes([n[0], n[1]]) as usize)?;
        java_string(data)
    }
    fn group(&mut self, depth: usize) -> io::Result<Compound> {
        let mut items = Vec::new();
        loop {
            let ty = self.byte()?;
            if ty == 0 {
                break;
            }
            let name = self.string()?;
            items.push((name, self.tag(ty, depth + 1)?))
        }
        Ok(Compound(items))
    }
    fn tag(&mut self, ty: u8, depth: usize) -> io::Result<Tag> {
        self.tags += 1;
        if depth > MAX_DEPTH || self.tags > MAX_TAGS {
            return Err(invalid("Слишком сложный NBT"));
        }
        let data = match ty {
            1..=6 => self.take([0, 1, 2, 4, 8, 4, 8][ty as usize])?.to_owned(),
            7 | 11 | 12 => {
                let start = self.input;
                let width = match ty {
                    7 => 1,
                    11 => 4,
                    _ => 8,
                };
                let n = self
                    .count()?
                    .checked_mul(width)
                    .ok_or_else(|| invalid("Размер массива NBT"))?;
                self.take(n)?;
                start[..4 + n].to_owned()
            }
            8 => {
                let mut v = Vec::new();
                write_string(&mut v, &self.string()?)?;
                v
            }
            9 => {
                let sub = self.byte()?;
                let count = self.count()?;
                if count > self.input.len() {
                    return Err(invalid("Список NBT оборван"));
                }
                let mut v = vec![sub];
                v.extend_from_slice(&(count as u32).to_be_bytes());
                if (1..=6).contains(&sub) {
                    let n = count * [0, 1, 2, 4, 8, 4, 8][sub as usize];
                    v.extend_from_slice(self.take(n)?);
                } else {
                    for _ in 0..count {
                        match self.tag(sub, depth + 1)? {
                            Tag::Group(g) => g.write(&mut v)?,
                            Tag::Value(_, bytes) => v.extend_from_slice(&bytes),
                        }
                    }
                }
                v
            }
            10 => return Ok(Tag::Group(self.group(depth)?)),
            _ => return Err(invalid(format!("Неизвестный тег NBT {ty}"))),
        };
        Ok(Tag::Value(ty, data))
    }
}
/// Accept Java's modified UTF-8 plus ordinary UTF-8 from external editors.
/// Keep independent surrogate halves intact, never substitute U+FFFD.
pub(crate) fn java_string(mut src: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(src.len());
    while let Some(&first) = src.first() {
        let n = match first {
            0 => {
                out.extend_from_slice(&[0xc0, 0x80]);
                src = &src[1..];
                continue;
            }
            1..=127 => 1,
            0xc0 if src.get(1) == Some(&0x80) => 2,
            0xc2..=0xdf => 2,
            0xe0 if src.get(1).is_some_and(|b| *b >= 0xa0) => 3,
            0xe1..=0xef => 3,
            0xf0..=0xf4 if src.len() >= 4 => {
                let s =
                    std::str::from_utf8(&src[..4]).map_err(|_| invalid("Повреждён UTF-8 в NBT"))?;
                for c in s.encode_utf16() {
                    out.extend_from_slice(&[
                        0xe0 | ((c >> 12) as u8),
                        0x80 | (((c >> 6) & 63) as u8),
                        0x80 | ((c & 63) as u8),
                    ])
                }
                src = &src[4..];
                continue;
            }
            _ => return Err(invalid("Некорректная строка NBT")),
        };
        if src.len() < n || src[1..n].iter().any(|b| b & 0xc0 != 0x80) {
            return Err(invalid("Неполная строка NBT"));
        }
        out.extend_from_slice(&src[..n]);
        src = &src[n..]
    }
    Ok(out)
}
