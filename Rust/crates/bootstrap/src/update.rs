//! Full EXE update protocol. Network access and executable handoff are
//! opt-in at build time to prevent a developer launcher installing latest.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
#[cfg(not(feature = "self-update"))]
use std::path::Path;

#[cfg(feature = "self-update")]
mod engine;
#[cfg(feature = "self-update")]
pub(crate) use engine::helper;
#[cfg(feature = "self-update")]
pub use engine::{check, confirm, install, prestart};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Startup {
    Continue,
    Exit,
    WaitForGame,
}

/// UI events for checking the channel and fetching one specific executable.
/// None of these transient fields belong to the release manifest format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Checking,
    Cached(u32),
    Starting(u32),
    Downloading(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub stage: Stage,
    pub downloaded: u64,
    pub total: u64,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub schema_version: u32,
    pub commit_sha: String,
    pub release_number: u32,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub published_at_utc: String,
    pub asset_name: String,
    pub sha256: String,
    pub size_bytes: u64,
}
impl Manifest {
    pub fn parse(data: &[u8]) -> Result<Self> {
        ensure!(data.len() <= 1024 * 1024, "Размер update.json");
        let value: Self =
            serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data))?;
        ensure!(
            value.schema_version == 2
                && value.asset_name == "LANMinecraft.exe"
                && (1..=i32::MAX as u32).contains(&value.release_number)
                && value.commit_sha.len() == 40
                && value.commit_sha.bytes().all(|b| b.is_ascii_hexdigit())
                && value.sha256.len() == 64
                && value.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                && (1..=i64::MAX as u64).contains(&value.size_bytes),
            "Неверный манифест обновления"
        );
        Ok(value)
    }
    pub fn available(&self, current: &str) -> bool {
        !current.trim().is_empty() && !self.commit_sha.eq_ignore_ascii_case(current.trim())
    }
}

#[cfg(not(feature = "self-update"))]
pub fn prestart(_: &Path, _: &str, _: bool) -> Result<Startup> {
    Ok(Startup::Continue)
}
#[cfg(not(feature = "self-update"))]
pub fn check(_: &Path, _: &str, _: impl FnMut(Progress) -> bool) -> Result<Option<Manifest>> {
    Ok(None)
}
#[cfg(not(feature = "self-update"))]
pub fn install(_: &Path, _: &str, _: bool) -> Result<()> {
    anyhow::bail!("Установка обновлений отключена в этой сборке")
}
#[cfg(not(feature = "self-update"))]
pub fn confirm(_: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) const RELEASE: &[u8] = br#"{"schemaVersion":2,"commitSha":"13a16b2739cf795f89da60c3210c936dc27066c1","releaseNumber":574,"version":"574","publishedAtUtc":"2027-01-01T11:37:59Z","assetName":"LANMinecraft.exe","sha256":"a4ea08771556f7af25b49e28bca39acae360863f99d37c9d95594b9ddf10eb46","sizeBytes":14763520}"#;
    #[test]
    fn manifest_round_trip_preserves_public_identity_and_drops_unknown_fields() -> Result<()> {
        let mut document: serde_json::Value = serde_json::from_slice(RELEASE)?;
        let expected = document.clone();
        document["deltaPatches"] = serde_json::json!([{"assetName": "unused.patch"}]);
        let serialized = serde_json::to_vec(&document)?;
        let manifest = Manifest::parse(&[b"\xef\xbb\xbf", serialized.as_slice()].concat())?;
        assert_eq!(serde_json::to_value(&manifest)?, expected);
        assert_eq!(manifest.asset_name, "LANMinecraft.exe");
        assert_eq!(manifest.schema_version, 2);
        assert!(!manifest.available(&format!(" {} ", manifest.commit_sha)));
        assert!(Manifest::parse(&vec![b' '; (1 << 20) + 1]).is_err());
        Ok(())
    }

    #[test]
    fn release_manifest_validates_identity_and_ignores_extra_fields() {
        let mut json: serde_json::Value = serde_json::from_slice(RELEASE).unwrap();
        json["delta"] = serde_json::json!({"ignored":true});
        let m = Manifest::parse(&serde_json::to_vec(&json).unwrap()).unwrap();
        assert!(!m.available(&m.commit_sha.to_ascii_uppercase()));
        assert!(!m.available(""));
        assert!(m.available(&"f".repeat(40)));
        for (key, value) in [
            ("assetName", serde_json::json!("other.exe")),
            ("schemaVersion", 3.into()),
            ("commitSha", "".into()),
            ("sha256", "bad".into()),
            ("sizeBytes", 0.into()),
        ] {
            let mut bad = json.clone();
            bad[key] = value;
            assert!(Manifest::parse(&serde_json::to_vec(&bad).unwrap()).is_err());
        }
    }
    #[test]
    #[cfg(not(feature = "self-update"))]
    fn developer_build_never_touches_the_release_channel() {
        assert_eq!(
            prestart(Path::new(""), "test", false).unwrap(),
            Startup::Continue
        );
        assert_eq!(
            check(Path::new(""), "test", |_| panic!("unexpected request")).unwrap(),
            None
        );
        assert!(install(Path::new(""), "test", true).is_err());
    }
}
