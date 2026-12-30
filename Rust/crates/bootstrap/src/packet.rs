use crate::native::bytes_hash;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const HEADER: usize = 72;
const MAX: usize = 512 * 1024 * 1024;
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Pin {
    pub kind: String,
    pub url: String,
    pub api_url: String,
    pub entry_path: String,
    pub size_bytes: usize,
    pub sha256: String,
    pub manifest_size_bytes: usize,
    pub manifest_sha256: String,
}
impl Pin {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.kind.as_str(), "assets" | "steam-native"),
            "Вид компонента"
        );
        let url = self
            .url
            .strip_prefix(
                "https://github.com/MarkZamore/LANMinecraft-Components/releases/download/",
            )
            .context("Источник компонента")?;
        let (tag, name) = url.split_once('/').context("Координаты компонента")?;
        ensure!(
            !tag.eq_ignore_ascii_case("latest")
                && [tag, name].iter().all(|v| v
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b))),
            "Требуется неизменяемая версия"
        );
        let id = self
            .api_url
            .strip_prefix(
                "https://api.github.com/repos/MarkZamore/LANMinecraft-Components/releases/assets/",
            )
            .context("Резервный источник компонента")?;
        ensure!(
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
            "Идентификатор компонента"
        );
        ensure!(
            self.size_bytes <= MAX
                && self.manifest_size_bytes <= self.size_bytes
                && (HEADER..=8 * 1024 * 1024).contains(&self.manifest_size_bytes),
            "Размер компонента"
        );
        for sha in [&self.sha256, &self.manifest_sha256] {
            ensure!(
                sha.len() == 64
                    && sha
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                "Контрольная сумма компонента"
            );
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct Entry {
    pub name: String,
    pub offset: usize,
    pub size: usize,
    pub hash: [u8; 32],
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n).context("Обрыв таблицы файлов")?;
        self.0 = tail;
        Ok(head)
    }
    fn number32(&mut self) -> Result<usize> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?) as usize)
    }
    fn number64(&mut self) -> Result<usize> {
        Ok(usize::try_from(u64::from_le_bytes(
            self.take(8)?.try_into()?,
        ))?)
    }
    fn name(&mut self, n: usize) -> Result<String> {
        ensure!((1..=1024).contains(&n), "Длина пути");
        let text = std::str::from_utf8(self.take(n)?)?;
        for part in text.split('/') {
            let stem = part
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            let reserved = matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ) || stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|v| v.chars().count() == 1 && "0123456789¹²³".contains(v));
            ensure!(
                !reserved
                    && !part.is_empty()
                    && !part.starts_with(' ')
                    && !part.ends_with([' ', '.'])
                    && part.encode_utf16().count() <= 255
                    && !part
                        .chars()
                        .any(|c| c.is_control() || "\\:<>\"|?*".contains(c)),
                "Небезопасный путь компонента"
            );
        }
        Ok(text.to_owned())
    }
}

pub(crate) fn parse(pin: &Pin, bytes: &[u8], full: bool) -> Result<Vec<Entry>> {
    let prefix = bytes
        .get(..pin.manifest_size_bytes)
        .context("Неполная таблица файлов")?;
    ensure!(
        bytes_hash(prefix) == pin.manifest_sha256,
        "Контрольная сумма таблицы"
    );
    if full {
        ensure!(
            bytes.len() == pin.size_bytes && bytes_hash(bytes) == pin.sha256,
            "Контрольная сумма архива"
        )
    } else {
        ensure!(bytes.len() == prefix.len(), "Лишние данные таблицы")
    }
    let mut r = Reader(prefix);
    ensure!(
        r.take(8)? == b"LMHOST01" && r.number32()? == 1,
        "Формат архива"
    );
    let count = r.number32()?;
    let entry_len = r.number32()?;
    ensure!(
        (1..=4096).contains(&count) && r.number32()? == 0 && r.number64()? == prefix.len() - HEADER,
        "Структура таблицы"
    );
    let size = r.number64()?;
    ensure!(size == pin.size_bytes - prefix.len(), "Размер тела");
    let digest = r.take(32)?;
    if full {
        ensure!(
            &Sha256::digest(&bytes[HEADER..])[..] == digest,
            "Контрольная сумма тела"
        )
    }
    ensure!(
        r.name(entry_len)? == pin.entry_path,
        "Точка входа компонента"
    );
    let mut seen = BTreeSet::new();
    let mut entries = Vec::with_capacity(count);
    let mut offset = 0;
    for _ in 0..count {
        let length = r.number32()?;
        let name = r.name(length)?;
        ensure!(
            seen.insert(name.to_uppercase()) && r.number64()? == offset,
            "Повтор пути или неверное смещение"
        );
        let len = r.number64()?;
        ensure!(len <= size - offset, "Запись за пределами архива");
        let hash: [u8; 32] = r.take(32)?.try_into()?;
        let start = prefix.len() + offset;
        if full {
            ensure!(
                Sha256::digest(&bytes[start..start + len])[..] == hash,
                "Повреждён файл компонента {name}"
            )
        }
        entries.push(Entry {
            name,
            offset: start,
            size: len,
            hash,
        });
        offset += len;
    }
    ensure!(
        r.0.is_empty() && offset == size && entries.iter().any(|e| e.name == pin.entry_path),
        "Неполный архив"
    );
    for name in &seen {
        for (end, _) in name.match_indices('/') {
            ensure!(
                !seen.contains(&name[..end]),
                "Имя файла совпадает с каталогом"
            );
        }
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(names: &[&str], edit: impl FnOnce(&mut [u8])) -> (Pin, Vec<u8>) {
        let mut table = Vec::from(names[0].as_bytes());
        for (offset, name) in names.iter().enumerate() {
            table.extend_from_slice(&(name.len() as u32).to_le_bytes());
            table.extend_from_slice(name.as_bytes());
            table.extend_from_slice(&(offset as u64).to_le_bytes());
            table.extend_from_slice(&1_u64.to_le_bytes());
            table.extend_from_slice(&Sha256::digest(b"x"));
        }
        edit(&mut table);
        let prefix = HEADER + table.len();
        let mut data = Vec::from(*b"LMHOST01");
        for value in [1, names.len() as u32, names[0].len() as u32, 0] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        data.extend_from_slice(&(table.len() as u64).to_le_bytes());
        data.extend_from_slice(&(names.len() as u64).to_le_bytes());
        table.resize(table.len() + names.len(), b'x');
        data.extend_from_slice(&Sha256::digest(&table));
        data.extend_from_slice(&table);
        let pin = Pin {
            kind: "assets".into(),
            url: "https://github.com/MarkZamore/LANMinecraft-Components/releases/download/pin/assets.pak".into(),
            api_url: "https://api.github.com/repos/MarkZamore/LANMinecraft-Components/releases/assets/123".into(),
            entry_path: names[0].into(),
            size_bytes: data.len(),
            sha256: bytes_hash(&data),
            manifest_size_bytes: prefix,
            manifest_sha256: bytes_hash(&data[..prefix]),
        };
        (pin, data)
    }

    #[test]
    fn full_packet_and_offline_manifest_require_matching_pins() -> Result<()> {
        let (mut pin, mut data) = packet(&["file", "dir/second"], |_| {});
        pin.validate()?;
        let entries = parse(&pin, &data, true)?;
        assert_eq!(entries[1].offset, pin.manifest_size_bytes + 1);
        assert_eq!(
            parse(&pin, &data[..pin.manifest_size_bytes], false)?.len(),
            2
        );
        assert!(parse(&pin, &data, false).is_err());
        assert!(parse(&pin, &data[..data.len() - 1], true).is_err());
        for limit in 0..pin.manifest_size_bytes {
            assert!(parse(&pin, &data[..limit], false).is_err());
        }
        *data.last_mut().unwrap() ^= 1;
        pin.sha256 = bytes_hash(&data);
        assert!(parse(&pin, &data, true).is_err());
        pin.url = pin.url.replace("/pin/", "/latest/");
        assert!(pin.validate().is_err());
        Ok(())
    }

    #[test]
    fn independently_reject_invalid_records_even_when_all_outer_digests_match() {
        for pair in [["a", "A"], ["a", "a/file"], ["a", "../a"]] {
            let (pin, bytes) = packet(&pair, |_| {});
            assert!(parse(&pin, &bytes, true).is_err());
        }
        for index in [6, 14, 22] {
            // For a one-byte name these are the offset, length and file hash.
            let (pin, bytes) = packet(&["a"], |table| table[index] ^= 1);
            assert!(parse(&pin, &bytes, true).is_err());
        }
    }
    #[test]
    fn path_checks_cover_windows_devices_and_streams() {
        for bad in [
            "",
            "..",
            "Nul.bin",
            "x/aux.txt",
            "a:stream",
            "dir/COM¹",
            "a\\b",
            "x/.",
            "/absolute",
            "a//b",
            "a /x",
            "a.\u{0}",
        ] {
            assert!(Reader(bad.as_bytes()).name(bad.len()).is_err(), "{bad}");
        }
    }
}
