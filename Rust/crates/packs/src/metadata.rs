//! Catch a broken numeric placeholder in a personal JAR. Published packs
//! own any repairs in their delivery recipes. Never edit an archive here.
use super::*;
use regex::Regex;
use std::{io::Seek, sync::LazyLock};
use zip::ZipArchive;

const MAX_METADATA: u64 = 256 * 1024;

fn broken_format(text: &str) -> bool {
    if !text.contains("${") {
        return false;
    }
    // Quote a bare placeholder just for parsing. Only a positive match at
    // the root pack.pack_format can stop a launch. Descriptions, nested
    // objects and unrelated syntax errors are left to the game.
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"("pack_format"\s*:\s*)(\$\{(?:pack_format_number|mod_id)\})(\s*[,}])"#)
            .unwrap()
    });
    let input = text.trim_start_matches('\u{feff}');
    let fixed = FIELD.replace_all(input, r#"$1"$2"$3"#);
    fixed != input
        && serde_json::from_str::<Value>(&fixed).is_ok_and(|v| {
            matches!(
                v["pack"]["pack_format"].as_str(),
                Some("${pack_format_number}" | "${mod_id}")
            )
        })
}

pub(super) fn inspect<R: Read + Seek>(zip: &mut ZipArchive<R>) -> Option<bool> {
    let entry = match zip.by_name("pack.mcmeta") {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Some(false),
        Err(_) => return None,
    };
    if entry.size() > MAX_METADATA {
        return None;
    }
    let mut text = String::new();
    entry
        .take(MAX_METADATA + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= MAX_METADATA).then(|| broken_format(&text))
}

/// Session-only. Keys are already computed full hashes, never mtimes.
#[derive(Default)]
pub(super) struct Cache(Mutex<HashMap<String, bool>>);

impl Cache {
    pub(super) fn lookup(&self, digest: &str, probe: impl FnOnce() -> Option<bool>) -> bool {
        let lock = || self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&cached) = lock().get(digest) {
            return cached;
        }
        let Some(broken) = probe() else {
            return false;
        };
        let mut cache = lock();
        if cache.len() >= 10_000 {
            cache.clear();
        }
        cache.insert(digest.into(), broken);
        broken
    }

    pub(super) fn check(&self, path: &Path, name: &str, digest: &str) -> Result<()> {
        if name.contains('/')
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
        {
            return Ok(());
        }
        let broken = self.lookup(digest, || {
            let mut zip = ZipArchive::new(std::io::BufReader::new(File::open(path).ok()?)).ok()?;
            inspect(&mut zip)
        });
        ensure!(
            !broken,
            "В {name} вместо числа в pack.mcmeta остался шаблон pack_format. Замените мод исправленной версией."
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unexpanded_number_in_the_root_pack_is_rejected() {
        assert!(broken_format(
            "\u{feff}{\"pack\":{\"pack_format\" : ${pack_format_number}\n, \"description\":\"${mod_id}\"}}"
        ));
        assert!(broken_format(r#"{"pack":{"pack_format":${mod_id}}}"#));
        for valid_or_undetermined in [
            r#"{"pack":{"pack_format":34,"description":"${pack_format_number} ${mod_id}"}}"#,
            r#"{"other":{"pack_format":${pack_format_number}},"pack":{"pack_format":34}}"#,
            r#"{"pack":{"description":{"pack_format":${pack_format_number}}}}"#,
            r#"{"pack":{"pack_format":${something_else}}}"#,
            r#"{"pack":{"pack_format":${pack_format_number}"#,
            r#"{"pack":{"pack_format":"${pack_format_number}"}}"#,
        ] {
            assert!(!broken_format(valid_or_undetermined));
        }
    }
}
