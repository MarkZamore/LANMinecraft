use serde_json::Value;
use std::{env, error::Error, fs, path::PathBuf};
#[path = "../../build/release.rs"]
mod release;

fn main() -> Result<(), Box<dyn Error>> {
    if env::var_os("CARGO_FEATURE_SELF_UPDATE").is_some() {
        release::number();
    }
    let source = "../../../tools/desktop-components.lock.json";
    println!("cargo:rerun-if-changed={source}");
    let lock: Value = serde_json::from_slice(&fs::read(source)?)?;
    if lock["schemaVersion"] != 1 || lock["protocolVersion"] != 1 {
        return Err("unknown desktop component protocol".into());
    }
    let components = lock["components"].as_array().ok_or("missing components")?;
    let mut selected = Vec::new();
    for kind in ["assets", "steam-native"] {
        let mut matching = components.iter().filter(|c| c["kind"] == kind);
        selected.push(matching.next().ok_or("missing desktop pin")?);
        if matching.next().is_some() {
            return Err("duplicate desktop pin".into());
        }
    }
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?).join("desktop.json"),
        serde_json::to_vec(&selected)?,
    )?;
    Ok(())
}
