use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{env, error::Error, fs, path::PathBuf, process::Command};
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
    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?);
    let helper = "../../../tools/Prepare-DesktopComponentTests.ps1";
    println!("cargo:rerun-if-changed={helper}");
    let mut command = Command::new("pwsh");
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-File",
        helper,
        "-RustEmbedOnly",
    ]);
    println!("cargo:rerun-if-env-changed=CARGO_NET_OFFLINE");
    if env::var("CARGO_NET_OFFLINE").is_ok_and(|v| v == "true") {
        command.arg("-NoDownload");
    }
    let result = command.output()?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr).into_owned().into());
    }
    let packets: Value = serde_json::from_slice(&result.stdout)?;
    let store = PathBuf::from("../../../artifacts/agent-runs/desktop-component-tests");
    for pin in &selected {
        let kind = pin["kind"].as_str().ok_or("missing kind")?;
        let src = store.join(packets[kind].as_str().ok_or("missing packet")?);
        let size = pin["sizeBytes"].as_u64().ok_or("missing size")?;
        let prefix = pin["manifestSizeBytes"]
            .as_u64()
            .ok_or("missing manifest size")?;
        if size > 512 * 1024 * 1024 || size != fs::metadata(&src)?.len() || prefix > size {
            return Err(format!("invalid {kind} packet length").into());
        }
        let bytes = fs::read(src)?;
        if bytes.len() as u64 != size
            || pin["sha256"] != format!("{:x}", Sha256::digest(&bytes))
            || pin["manifestSha256"] != format!("{:x}", Sha256::digest(&bytes[..prefix as usize]))
        {
            return Err(format!("invalid {kind} packet or manifest hash").into());
        }
        fs::write(out.join(format!("{kind}.pak")), bytes)?;
    }
    fs::write(out.join("desktop.json"), serde_json::to_vec(&selected)?)?;
    Ok(())
}
