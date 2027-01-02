//! Wire framing shared by the six launcher protocols.
use serde::{Serialize, de::DeserializeOwned};
use std::io::{self, Read, Write};

pub const PROTOCOL_VERSION: u32 = lm_io::PORTABLE_FORMAT;
pub const MAX_JSON_FRAME: usize = 12 * 1024 * 1024;
pub const NETWORK: &str = "MinecraftPortableNetwork1";
pub const WORLD: &str = "MinecraftPortableWorld";
pub const PACK: &str = "MinecraftPortablePack";
pub const WAYPOINTS: &str = "MinecraftPortableWaypoints";
pub const HELLO: &str = "MinecraftPortableHello";
pub const SKIN: &str = "MinecraftPortableSkin";
pub const REPORT: &str = "MinecraftPortableBugReport";

pub fn compatible(version: u32) -> bool {
    (1..=PROTOCOL_VERSION).contains(&version)
}

pub(crate) fn invalid(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

pub fn read_frame(stream: &mut impl Read) -> io::Result<Vec<u8>> {
    read_bounded(stream, MAX_JSON_FRAME)
}

pub fn read_bounded(stream: &mut impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut len = [0; 4];
    stream.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > limit.min(MAX_JSON_FRAME) {
        return Err(invalid("Неверная длина кадра"));
    }
    let mut buf = vec![0; len];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

pub fn read_json<T: DeserializeOwned>(stream: &mut impl Read) -> io::Result<T> {
    serde_json::from_slice(&read_frame(stream)?).map_err(invalid)
}

/// Match the escaping used by System.Text.Json's Web defaults, including
/// uppercase UTF-16 escapes in header text and supplementary characters.
struct Web;
impl serde_json::ser::Formatter for Web {
    fn write_string_fragment<W: ?Sized + Write>(&mut self, w: &mut W, s: &str) -> io::Result<()> {
        let mut start = 0;
        for (at, c) in s.char_indices() {
            if c.is_ascii() && !matches!(c, '&' | '\'' | '+' | '<' | '>' | '\x60' | '\x7f') {
                continue;
            }
            w.write_all(&s.as_bytes()[start..at])?;
            for n in c.encode_utf16(&mut [0; 2]) {
                write!(w, "\\u{n:04X}")?;
            }
            start = at + c.len_utf8();
        }
        w.write_all(&s.as_bytes()[start..])
    }

    fn write_char_escape<W: ?Sized + Write>(
        &mut self,
        w: &mut W,
        c: serde_json::ser::CharEscape,
    ) -> io::Result<()> {
        use serde_json::ser::CharEscape;
        match c {
            CharEscape::Quote => w.write_all(b"\\u0022"),
            CharEscape::AsciiControl(n) => write!(w, "\\u{n:04X}"),
            other => serde_json::ser::CompactFormatter.write_char_escape(w, other),
        }
    }
}

struct Frame(Vec<u8>);
impl Write for Frame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_JSON_FRAME - self.0.len() {
            return Err(invalid("Слишком большой JSON"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn write_json(stream: &mut impl Write, value: &(impl Serialize + ?Sized)) -> io::Result<()> {
    let mut body = Frame(Vec::new());
    value
        .serialize(&mut serde_json::Serializer::with_formatter(&mut body, Web))
        .map_err(invalid)?;
    stream.write_all(&(body.0.len() as u32).to_be_bytes())?;
    stream.write_all(&body.0)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protocol_requires_a_positive_supported_version() {
        assert!(!compatible(0));
        assert!(compatible(1));
        assert!(compatible(PROTOCOL_VERSION));
        assert!(!compatible(PROTOCOL_VERSION + 1));
    }

    #[test]
    fn invalid_lengths_do_not_allocate() {
        for n in [0_u32, MAX_JSON_FRAME as u32 + 1, u32::MAX] {
            assert_eq!(
                read_frame(&mut n.to_be_bytes().as_slice())
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
    #[test]
    fn exact_frame_and_payload_boundaries() {
        let mut out = Vec::new();
        write_json(&mut out, "Привет🌍").unwrap();
        out.extend_from_slice(b"raw");
        let mut stream = out.as_slice();
        assert_eq!(read_json::<String>(&mut stream).unwrap(), "Привет🌍");
        assert_eq!(stream, b"raw");
    }
}
