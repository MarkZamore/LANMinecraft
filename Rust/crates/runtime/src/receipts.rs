//! Schema 6 belongs to a pack. Schema 1 belongs to the loader and may be
//! reused by an unrelated pack only with the same loader and library sources.
use crate::{Descriptor, Preparation, store::*};
use anyhow::{Context, Result, ensure};
use lm_io::safe_join;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

fn version(d: &Descriptor) -> &str {
    if d.loader == "forge" {
        d.version
            .strip_prefix(&format!("{}-", d.game))
            .unwrap_or(&d.version)
    } else {
        &d.version
    }
}
fn profiles(d: &Descriptor) -> Vec<String> {
    let mut list = vec![d.profile_id()];
    if d.loader == "forge" {
        list.push(format!("{}-forge{}-{}", d.game, d.game, version(d)));
    }
    list
}
fn identity(d: &Descriptor) -> Value {
    let n = match d.loader.as_str() {
        "forge" => 1,
        "neoforge" => 2,
        "fabric" => 3,
        "quilt" => 4,
        "legacyfabric" => 5,
        _ => 0,
    };
    json!({"minecraftVersion":d.game,"type":n,"version":version(d)})
}
pub fn sources(pack: &Path) -> Result<(Value, String)> {
    let file = safe_join(pack, Path::new("launcher/runtime-libraries.json"))?;
    if !file.try_exists()? {
        return Ok((Value::Null, String::new()));
    }
    let value = json_file(&file, 128 << 10)?;
    let mut normalized = BTreeMap::new();
    let mut lines = BTreeSet::new();
    for (sha, row) in value
        .as_object()
        .context("Не указан список резервных библиотек")?
    {
        let sha = sha.to_ascii_lowercase();
        verify_hex(&sha, 40)?;
        let hash = text(row, "sha256")?.to_ascii_lowercase();
        verify_hex(&hash, 64)?;
        let url = url::Url::parse(text(row, "url")?)?;
        let fields: Vec<_> = url.path().split('/').collect();
        ensure!(
            url.scheme() == "https"
                && url.host_str() == Some("github.com")
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && fields.len() == 7
                && fields[3] == "releases"
                && fields[4] == "download"
                && fields[6].ends_with(".jar"),
            "Неверный адрес резервной библиотеки"
        );
        lines.insert(format!("{sha} {hash} {url}"));
        ensure!(normalized.insert(sha, row).is_none(), "Повтор библиотеки");
    }
    let key = if lines.is_empty() {
        String::new()
    } else {
        sha256(lines.into_iter().collect::<Vec<_>>().join("\n").as_bytes())
    };
    Ok((serde_json::to_value(normalized)?, key))
}
fn shareable(rel: &str) -> bool {
    ["Shared/assets/", "Shared/libraries/", "Shared/versions/"]
        .iter()
        .any(|s| rel.starts_with(s))
        && rel != "Shared/versions/version_manifest_v2.json"
}
fn verified(ctx: &Preparation<'_>, files: &Value, rel: &str) -> bool {
    let Some(hash) = files[rel]["sha256"].as_str() else {
        return false;
    };
    let Some(size) = files[rel]["sizeBytes"].as_u64() else {
        return false;
    };
    verify_hex(hash, 64).is_ok()
        && shareable(rel)
        && safe_join(&ctx.launcher, Path::new(rel))
            .is_ok_and(|p| matches(&p, Some(size), Some(hash)))
}
// Mojang sometimes updates a version JSON without replacing the client JAR.
// Only another installed pack's *verified* schema-6 receipt can attest to
// that new base. The receiving pack must still prove its own loader.
struct SharedBase {
    profile: String,
    client: String,
    pins: BTreeMap<String, Value>,
}
impl SharedBase {
    fn from_pack(ctx: &Preparation<'_>, donor: &Value) -> Result<Self> {
        let game = &ctx.desc.game;
        let profile = format!("Shared/versions/{game}/{game}.json");
        let client = format!("Shared/versions/{game}/{game}.jar");
        let files = &donor["files"];
        let base = cached_profile(ctx, &safe_join(&ctx.launcher, Path::new(&profile))?, donor)?;
        let jar = safe_join(&ctx.launcher, Path::new(&client))?;
        let artifact = crate::game::artifact(jar, &base["downloads"]["client"])?;
        ensure!(
            matches!(
                url(&artifact.source)?.host_str(),
                Some("piston-data.mojang.com" | "launcher.mojang.com")
            ) && verified(ctx, files, &client)
                && artifact.valid(),
            "Непроверенный общий клиент Minecraft"
        );
        let mut pins = BTreeMap::from([
            (profile.clone(), files[&profile].clone()),
            (client.clone(), files[&client].clone()),
        ]);
        let id = segment(text(&base["assetIndex"], "id")?)?;
        let index = format!("Shared/assets/indexes/{id}.json");
        // This may be a derived 558 index. Never inherit one from a
        // different base nor trust a new index just because the ID matches.
        if verified(ctx, files, &index) {
            pins.insert(index.clone(), files[&index].clone());
        }
        Ok(Self {
            profile,
            client,
            pins,
        })
    }

    fn same_client(&self, files: &Value) -> bool {
        let old = &files[&self.profile];
        let client = &self.pins[&self.client];
        old["sha256"]
            .as_str()
            .is_some_and(|s| verify_hex(s, 64).is_ok())
            && old["sizeBytes"].as_u64().is_some_and(|n| n > 0)
            && !same_digest(old, &self.pins[&self.profile])
            && same_digest(&files[&self.client], client)
            && files[&self.client]["sizeBytes"] == client["sizeBytes"]
    }

    fn bind(self, mut row: Value) -> Result<Value> {
        if row.is_null() {
            // A new pack can reuse the base only. No descriptor or schema
            // here, so loaders::prepare will not accept a local child JSON.
            return Ok(json!({"files":self.pins}));
        }
        let files = row["files"]
            .as_object_mut()
            .context("Квитанция без проверенных файлов")?;
        files.retain(|key, _| !key.starts_with("Shared/assets/indexes/"));
        files.extend(self.pins);
        // The merged receipt must actually be persisted on success.
        row["javaRuntimeId"] = Value::Null;
        Ok(row)
    }
}

fn same_digest(a: &Value, b: &Value) -> bool {
    a["sha256"]
        .as_str()
        .zip(b["sha256"].as_str())
        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// Check the bytes actually parsed, including on a normal cached launch.
pub fn cached_profile(ctx: &Preparation<'_>, path: &Path, row: &Value) -> Result<Value> {
    let game = &ctx.desc.game;
    let pin = &row["files"][format!("Shared/versions/{game}/{game}.json")];
    let bytes = crate::store::read(path, 8 << 20)?;
    ensure!(
        pin["sizeBytes"] == bytes.len()
            && text(pin, "sha256")?.eq_ignore_ascii_case(&sha256(&bytes))
    );
    let base: Value =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))?;
    ensure!(base["id"] == *game && base["downloads"]["client"].is_object());
    Ok(base)
}

fn prove(ctx: &Preparation<'_>, state: &Value, id: &str, base: Option<&SharedBase>) -> bool {
    let files = &state["files"];
    let game = &ctx.desc.game;
    let valid_base = match base {
        Some(b) => b.same_client(files),
        None => verified(ctx, files, &format!("Shared/versions/{game}/{game}.json")),
    };
    if !valid_base
        || id != game && !verified(ctx, files, &format!("Shared/versions/{id}/{id}.json"))
    {
        return false;
    }
    if let Some(outputs) = state["loaderFiles"].as_array() {
        if matches!(ctx.desc.loader.as_str(), "forge" | "neoforge") && outputs.is_empty() {
            return false;
        }
        if !outputs.iter().all(|s| {
            s.as_str()
                .is_some_and(|p| p.starts_with("Shared/libraries/") && verified(ctx, files, p))
        }) {
            return false;
        }
    }
    true
}
fn shared_path(shared: &Path, id: &str, name: &str) -> Result<PathBuf> {
    safe_join(shared, &Path::new("versions").join(segment(id)?).join(name))
}
fn read_pack(
    ctx: &Preparation<'_>,
    folder: &Path,
    d: &Descriptor,
    base: Option<&SharedBase>,
) -> Result<Value> {
    let row = json_file(
        &safe_join(folder, Path::new(".portable-runtime.json"))?,
        32 << 20,
    )?;
    let id = text(&row, "profileId")?;
    ensure!(
        row["schemaVersion"] == 6
            && row["descriptorHash"] == d.hash
            && profiles(d).iter().any(|s| s == id)
            && prove(ctx, &row, id, base),
        "Нет проверенной квитанции сборки"
    );
    Ok(row)
}
fn linked(ctx: &Preparation<'_>, source: &str, base: Option<&SharedBase>) -> Result<Value> {
    let desc = &ctx.desc;
    if let Ok(old) = read_pack(ctx, &ctx.runtime, desc, base)
        && old["librarySourceKey"].as_str().unwrap_or_default() == source
    {
        return Ok(old);
    }
    if desc.loader != "vanilla" {
        for id in profiles(desc) {
            let receipt = shared_path(&ctx.shared, &id, ".portable-loader.json")?;
            let Ok(mut row) = json_file(&receipt, 16 << 20) else {
                continue;
            };
            if row["schemaVersion"] != 1
                || row["profileId"] != id
                || row["identity"] != identity(desc)
                || row["librarySourceKey"] != source
                || !row["loaderFiles"].is_array()
                || !prove(ctx, &row, &id, base)
            {
                continue;
            }
            row["schemaVersion"] = json!(6);
            row["descriptorHash"] = json!(desc.hash);
            return Ok(row);
        }
    }
    Ok(Value::Null)
}

pub fn read(ctx: &Preparation<'_>, source: &str) -> Result<Value> {
    let desc = &ctx.desc;
    let direct = linked(ctx, source, None)?;
    if !direct.is_null() || !source.is_empty() {
        return Ok(direct);
    }
    let mut base = None;
    for folder in ["PackRuntimes", "Runtimes"] {
        let root = safe_join(&ctx.launcher, Path::new(folder))?;
        if !root.is_dir() {
            continue;
        }
        for item in fs::read_dir(&root)? {
            ctx.request.check()?;
            let name = item?.file_name();
            let Ok(dir) = safe_join(&root, Path::new(&name)) else {
                continue;
            };
            if dir == ctx.runtime || !dir.is_dir() {
                continue;
            }
            let Ok(pack) = safe_join(&ctx.request.minecraft, &Path::new("Packs").join(&name))
            else {
                continue;
            };
            let Ok(d) = Descriptor::read(&pack) else {
                continue;
            };
            if d.game != desc.game || !sources(&pack).is_ok_and(|(_, key)| key.is_empty()) {
                continue;
            }
            let Ok(mut row) = read_pack(ctx, &dir, &d, None) else {
                continue;
            };
            if !row["librarySourceKey"].is_null() && row["librarySourceKey"] != "" {
                continue;
            }
            if identity(&d) == identity(desc) {
                row["descriptorHash"] = json!(desc.hash);
                row["javaRuntimeId"] = Value::Null;
                return Ok(row);
            }
            if base.is_none() {
                base = SharedBase::from_pack(ctx, &row).ok();
            }
        }
    }
    if let Some(base) = base {
        let row = linked(ctx, source, Some(&base))?;
        return base.bind(row);
    }
    Ok(Value::Null)
}

#[cfg(test)]
#[path = "base_checks.rs"]
pub(crate) mod base_checks;

pub fn write(ctx: &Preparation<'_>, state: &Value, key: &str) -> Result<()> {
    let id = text(state, "profileId")?;
    let d = &ctx.desc;
    let files = state["files"].as_object().context("Квитанция без файлов")?;
    let ident = identity(d);
    if d.loader != "vanilla" {
        let subset: BTreeMap<_, _> = files.iter().filter(|(p, _)| shareable(p)).collect();
        let outputs: Vec<_> = subset
            .keys()
            .filter(|p| {
                p.starts_with("Shared/libraries/net/")
                    && (p.contains("/minecraftforge/forge/")
                        || p.contains("/neoforged/neoforge/")
                        || p.contains("/neoforged/minecraft-client-patched/")
                        || p.contains("/minecraft/client/"))
                    && p.ends_with(".jar")
                    && matches!(d.loader.as_str(), "forge" | "neoforge")
            })
            .collect();
        let receipt = shared_path(&ctx.shared, id, ".portable-loader.json")?;
        let doc = json!({"schemaVersion":1,"identity":ident,"profileId":id,"librarySourceKey":key,"loaderFiles":outputs,"files":subset});
        if json_file(&receipt, 16 << 20).ok().as_ref() != Some(&doc) {
            write_json(&receipt, &doc)?;
        }
    }
    for name in BTreeSet::from([id, &d.game]) {
        let owner = shared_path(&ctx.shared, name, ".portable-profile-owner.json")?;
        if owner.try_exists()?
            && !json_file(&owner, 128 << 10).is_ok_and(|v| {
                v["schemaVersion"] == 1 && v["profileId"] == name && v["files"].is_object()
            })
        {
            continue;
        }
        let mut controlled = BTreeMap::new();
        for suffix in ["json", "jar"] {
            let leaf = format!("{name}.{suffix}");
            if let Some(file) = files.get(&format!("Shared/versions/{name}/{leaf}")) {
                controlled.insert(leaf, text(file, "sha256")?.to_owned());
            }
        }
        let receipt = shared_path(&ctx.shared, name, ".portable-loader.json")?;
        if name != d.game && receipt.is_file() {
            controlled.insert(".portable-loader.json".into(), hash_file(&receipt, false)?);
        }
        let base = name == d.game;
        let doc = json!({"schemaVersion":1,"profileId":name,"minecraftVersion":d.game,
            "loaderType":if base{json!(0)}else{ident["type"].clone()},"loaderVersion":if base{Value::Null}else{ident["version"].clone()},
            "files":controlled});
        if json_file(&owner, 128 << 10).ok().as_ref() != Some(&doc) {
            write_json(&owner, &doc)?;
        }
    }
    Ok(())
}
#[test]
fn shared_reuse_rejects_foreign_profile_and_corrupt_json() -> Result<()> {
    let exe = std::env::current_exe()?;
    let root = OwnedPath::directory(exe.parent().unwrap(), "loader-verification")?;
    let launcher = root.0.join("Launcher");
    let shared = launcher.join("Shared");
    let runtime = launcher.join("PackRuntimes/Demo");
    let request = crate::LaunchRequest::new(
        &root.0,
        root.0.join("Packs/Demo"),
        root.0.join("Personal/Instances/Demo"),
        "ExamplePlayer",
        "unused",
        0,
        2,
    );
    let desc = Descriptor::parse(
        &json!({"schemaVersion":1,"minecraftVersion":"1.21.1","loader":{"type":"fabric","version":"0.19.5"}}),
    )?;
    let id = desc.profile_id();
    let ctx = Preparation {
        request: &request,
        http: lm_io::Http::new()?,
        progress: &|_| {},
        desc,
        launcher,
        shared,
        runtime,
    };
    let mut files = BTreeMap::new();
    for name in [&id, &ctx.desc.game] {
        let leaf = format!("Shared/versions/{name}/{name}.json");
        let value = serde_json::to_vec(&json!({"id":name,"inheritsFrom":"1.21.1"}))?;
        lm_io::write_atomic(&ctx.launcher.join(&leaf), &value)?;
        files.insert(
            leaf,
            json!({"sizeBytes":value.len(),"sha256":sha256(&value)}),
        );
    }
    let pack_state =
        json!({"schemaVersion":6,"descriptorHash":ctx.desc.hash,"profileId":id,"files":files});
    assert!(
        read(&ctx, "")?.is_null(),
        "ID without receipt must never authorize a JVM profile"
    );
    write(&ctx, &pack_state, "")?;
    let recovered = read(&ctx, "")?;
    assert_eq!(recovered["profileId"], id);
    assert!(read(&ctx, "different mirror")?.is_null());
    let sidecar = shared_path(&ctx.shared, &id, ".portable-loader.json")?;
    let mut current = json_file(&sidecar, 1 << 20)?;
    current["identity"]["type"] = json!(4);
    write_json(&sidecar, &current)?;
    assert!(read(&ctx, "")?.is_null());
    write(&ctx, &pack_state, "")?;
    let profile = shared_path(&ctx.shared, &id, &format!("{id}.json"))?;
    let mut bytes = fs::read(&profile)?;
    bytes[1] = b' ';
    fs::write(&profile, &bytes)?;
    assert!(read(&ctx, "")?.is_null());
    assert_eq!(fs::read(&profile)?, bytes);
    Ok(())
}
