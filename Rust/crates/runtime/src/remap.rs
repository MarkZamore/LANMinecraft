//! Compose Mojang's ProGuard names with the selected loader's TSRG2 or Tiny v1 table.
//! Read only the namespaces installed for this game. Never consult content mods.
use super::mappings::{Properties, Sources};
use crate::{Preparation, store::*};
use anyhow::{Context, Result, ensure};
use lm_io::safe_join;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};
use zip::ZipArchive;

fn scoped(root: &Path, group: &str, version: &str, suffix: &str) -> Result<Option<PathBuf>> {
    let dir = safe_join(root, &Path::new("libraries").join(group))?;
    if !dir.try_exists()? {
        return Ok(None);
    }
    let mut files = Vec::new();
    for item in fs::read_dir(&dir)? {
        let name = item?.file_name().to_string_lossy().into_owned();
        if name != version && !name.starts_with(&format!("{version}-")) {
            continue;
        }
        let sub = safe_join(&dir, Path::new(&name))?;
        if !sub.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&sub)? {
            let name = entry?.file_name();
            if name.to_string_lossy().ends_with(suffix) {
                files.push(safe_join(&sub, Path::new(&name))?);
            }
        }
    }
    files.sort();
    Ok(files.into_iter().next())
}

#[derive(Default)]
struct Table {
    // Explicitly selected only for a NeoForge client with official names
    // and no merged mapping. A partial SRG/Tiny table never implies this.
    official: bool,
    classes: HashMap<String, String>,
    members: HashMap<String, String>,
    hierarchy: HashMap<String, Vec<String>>,
}
impl Table {
    fn read(data: &str) -> Result<Self> {
        let mut table = Self::default();
        let mut lines = data.lines();
        let header = lines.next().context("Пустая таблица классов")?;
        let tiny = header.starts_with("v1\tofficial\tintermediary");
        ensure!(
            tiny || header.starts_with("tsrg2 "),
            "Неизвестная таблица классов"
        );
        let mut owner = "";
        for line in lines {
            if line.starts_with("\t\t") {
                continue;
            }
            let f: Vec<_> = line.split_whitespace().collect();
            let (class, name, descriptor, runtime) = if tiny {
                match f.as_slice() {
                    ["CLASS", a, b, ..] => {
                        table.classes.insert((*a).into(), (*b).into());
                        continue;
                    }
                    ["FIELD", a, _, b, c, ..] => (*a, *b, "", *c),
                    ["METHOD", a, d, b, c, ..] => (*a, *b, *d, *c),
                    _ => continue,
                }
            } else {
                match f.as_slice() {
                    [a, b, ..] if !line.starts_with('\t') => {
                        owner = a;
                        table.classes.insert((*a).into(), (*b).into());
                        continue;
                    }
                    [a, b] => (owner, *a, "", *b),
                    [a, d, b, ..] if d.starts_with('(') => (owner, *a, *d, *b),
                    _ => continue,
                }
            };
            table
                .members
                .insert(format!("{class} {name} {descriptor}"), runtime.into());
        }
        Ok(table)
    }
}
fn alias(a: &str, b: &str) -> String {
    if a == b {
        a.to_owned()
    } else {
        format!("{a},{b}")
    }
}
fn java_type(ty: &str, classes: &HashMap<String, String>) -> String {
    let mut name = ty;
    let mut result = String::new();
    while let Some(base) = name.strip_suffix("[]") {
        result.push('[');
        name = base;
    }
    match name {
        "int" => result.push('I'),
        "short" => result.push('S'),
        "byte" => result.push('B'),
        "char" => result.push('C'),
        "boolean" => result.push('Z'),
        "long" => result.push('J'),
        "float" => result.push('F'),
        "double" => result.push('D'),
        "void" => result.push('V'),
        _ => {
            result.push('L');
            let n = name.replace('.', "/");
            result.push_str(classes.get(&n).unwrap_or(&n));
            result.push(';');
        }
    }
    result
}
fn descriptor(args: &str, result: &str, classes: &HashMap<String, String>) -> String {
    let mut s = String::from("(");
    for p in args.split(',').filter(|s| !s.is_empty()) {
        s.push_str(&java_type(p, classes));
    }
    s.push(')');
    s.push_str(&java_type(result, classes));
    s
}
struct Member {
    names: String,
    descriptors: String,
    official: String,
}
struct Names {
    classes: HashMap<String, String>,
    members: HashMap<String, Vec<Member>>,
}
impl Names {
    fn compose(source: &str, table: &Table) -> Self {
        let required: std::collections::HashSet<_> = include_str!("mapped.properties")
            .lines()
            .filter_map(|s| s.split_whitespace().nth(1))
            .map(|s| format!("net/minecraft/{s}"))
            .collect();
        let mut raw = HashMap::new();
        for line in source
            .lines()
            .filter(|line| line.ends_with(':') && !line.starts_with('#'))
        {
            if let Some((canonical, obf)) = line.trim_end_matches(':').split_once(" -> ") {
                raw.insert(canonical.replace('.', "/"), obf.replace('.', "/"));
            }
        }
        let mut classes = HashMap::new();
        let mut live = HashMap::new();
        for (k, v) in &raw {
            let runtime = table.classes.get(v).unwrap_or(k);
            classes.insert(k.clone(), alias(runtime, v));
            live.insert(k.clone(), runtime.clone());
        }
        let mut members: HashMap<String, Vec<Member>> = HashMap::new();
        let mut owner = String::new();
        for line in source.lines() {
            if line.starts_with('#') {
                continue;
            }
            if !line.starts_with(' ') {
                owner = line
                    .split_once(" -> ")
                    .map(|(s, _)| s.replace('.', "/"))
                    .unwrap_or_default();
                continue;
            }
            let Some(class) = raw.get(&owner) else {
                continue;
            };
            if !required.contains(&owner) {
                continue;
            }
            let Some((decl, obf)) = line.trim().split_once(" -> ") else {
                continue;
            };
            let Some((ty, signature)) = decl.split_once(' ') else {
                continue;
            };
            let ty = ty.rsplit(':').next().unwrap_or(ty);
            let (name, canonical, original, runtime) =
                if let Some((name, tail)) = signature.split_once('(') {
                    let Some((args, _)) = tail.split_once(')') else {
                        continue;
                    };
                    if name.starts_with('<') {
                        continue;
                    }
                    (
                        name,
                        format!("({args})"),
                        descriptor(args, ty, &raw),
                        descriptor(args, ty, &live),
                    )
                } else {
                    (signature, String::new(), String::new(), String::new())
                };
            let key = format!("{class} {obf} {original}");
            let mapped = table.members.get(&key).or_else(|| {
                if original.is_empty() {
                    return None;
                }
                table
                    .hierarchy
                    .get(class)?
                    .iter()
                    .skip(1)
                    .find_map(|sup| table.members.get(&format!("{sup} {obf} {original}")))
            });
            let Some(mapped) = mapped
                .map(String::as_str)
                .or_else(|| table.official.then_some(name))
            else {
                continue;
            };
            members
                .entry(format!("{owner} {name}"))
                .or_default()
                .push(Member {
                    names: alias(mapped, obf),
                    descriptors: alias(&runtime, &original),
                    official: canonical,
                });
        }
        Self { classes, members }
    }
    /// Keep a feature indivisible. Missing any member disables that family of hooks.
    fn apply(&self, rules: &str, props: &mut Properties) -> Option<()> {
        let mut add = Properties::new();
        for rule in rules
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            if let Some((k, v)) = rule.split_once('=') {
                add.insert(k.into(), v.into());
                continue;
            }
            let fields: Vec<_> = rule.split_whitespace().collect();
            let property = *fields.first()?;
            let class = format!("net/minecraft/{}", fields.get(1)?);
            if property.ends_with("Classes") {
                let mut aliases = self.classes.get(&class)?.clone();
                if fields.get(2) == Some(&"dotted") {
                    aliases = aliases.replace('/', ".");
                }
                add.insert(property.into(), aliases);
            } else {
                let methods = fields.get(2)?;
                let args = fields.get(3).copied().unwrap_or_default();
                let member = methods.split('|').find_map(|name| {
                    self.members
                        .get(&format!("{class} {name}"))?
                        .iter()
                        .find(|m| {
                            if property.ends_with("Fields") {
                                m.official.is_empty()
                            } else if args.is_empty() {
                                !m.official.is_empty()
                            } else {
                                m.official.contains(args)
                                    || property == "steamDiscoveryLanAddMethods"
                                        && m.official == "(java.lang.String,java.lang.String)"
                            }
                        })
                });
                // Before Component.literal and PublishCommand.getSuccessMessage
                // the native screens constructed components directly.
                let Some(member) = member else {
                    match property {
                        "publishSuccessMethods" => {
                            self.apply("componentTranslatableWithArgsMethods network/chat/Component translatable (java.lang.String,java.lang.Object[])",&mut add)
                                .or_else(||self.apply("translatableComponentClasses network/chat/TranslatableComponent dotted",&mut add))?;
                        }
                        "steamDiscoveryComponentLiteralMethods" => {
                            self.apply("steamDiscoveryLiteralComponentClasses network/chat/TextComponent dotted",&mut add)?;
                            add.insert(property.into(), String::new());
                        }
                        "steamDiscoveryLanEntryNarrationMethods" => {
                            add.insert(property.into(), String::new());
                        }
                        _ => return None,
                    }
                    continue;
                };
                add.insert(property.into(), member.names.clone());
                if fields.get(4) == Some(&"descriptor") {
                    add.insert(
                        format!("{}Descriptors", property.strip_suffix("Methods")?),
                        member.descriptors.clone(),
                    );
                }
            }
        }
        props.extend(add);
        Some(())
    }
}
fn data(root: &Path, game: &str, loader: &str) -> Result<Option<(PathBuf, Names)>> {
    let Some(proguard) = scoped(root, "net/minecraft/client", game, "-mappings.txt")? else {
        return Ok(None);
    };
    let (path, data) = if loader == "neoforge" {
        if let Some(path) = scoped(root, "net/neoforged/neoform", game, "-mappings-merged.txt")? {
            let bytes = read(&path, 64 << 20)?;
            (path, bytes)
        } else {
            let bytes = read(&proguard, 64 << 20)?;
            let names = Names::compose(
                std::str::from_utf8(&bytes)?,
                &Table {
                    official: true,
                    ..Table::default()
                },
            );
            return Ok(Some((proguard, names)));
        }
    } else if loader == "forge" {
        let Some(path) = scoped(
            root,
            "de/oceanlabs/mcp/mcp_config",
            game,
            "-mappings-merged.txt",
        )?
        else {
            return Ok(None);
        };
        let bytes = read(&path, 64 << 20)?;
        (path, bytes)
    } else {
        let Some(path) = scoped(root, "net/fabricmc/intermediary", game, ".jar")? else {
            return Ok(None);
        };
        let mut zip = ZipArchive::new(File::open(&path)?)?;
        let mut bytes = Vec::new();
        zip.by_name("mappings/mappings.tiny")?
            .take(64 << 20)
            .read_to_end(&mut bytes)?;
        (path, bytes)
    };
    let mut table = Table::read(std::str::from_utf8(&data)?)?;
    let bytes = read(&proguard, 64 << 20)?;
    let source = std::str::from_utf8(&bytes)?;
    if matches!(loader, "fabric" | "quilt") {
        let required: std::collections::HashSet<_> = include_str!("mapped.properties")
            .lines()
            .filter_map(|s| s.split_whitespace().nth(1))
            .map(|s| format!("net.minecraft.{}", s.replace('/', ".")))
            .collect();
        let selected = source.lines().filter_map(|line| {
            let (canonical, obf) = line.strip_suffix(':')?.split_once(" -> ")?;
            required.contains(canonical).then(|| obf.replace('.', "/"))
        });
        table.hierarchy = crate::hierarchy::load(
            &safe_join(root, Path::new(&format!("versions/{game}/{game}.jar")))?,
            selected,
        )?;
    }
    let aliases = Names::compose(source, &table);
    Ok(Some((path, aliases)))
}

pub(super) fn extend(
    ctx: &Preparation<'_>,
    client: &Path,
    transport: Option<&str>,
    properties: &mut Properties,
    targets: &mut Sources,
    sources: &mut Sources,
) -> Result<Option<PathBuf>> {
    let d = &ctx.desc;
    let forge = d.loader == "forge";
    if !forge && !matches!(d.loader.as_str(), "fabric" | "quilt" | "neoforge") {
        return Ok(None);
    }
    let version = if d.version.starts_with(&format!("{}-", d.game)) {
        d.version.clone()
    } else {
        format!("{}-{}", d.game, d.version)
    };
    let jar = |classifier: &str| {
        safe_join(
            &ctx.shared,
            Path::new(&format!(
                "libraries/net/minecraftforge/forge/{version}/forge-{version}-{classifier}.jar"
            )),
        )
    };
    let mut jars = Vec::new();
    if d.loader == "neoforge" {
        // Only use the selected patcher's output. Other versions can coexist
        // in Shared, and the obfuscated base client alone is insufficient.
        let release = segment(&d.version)?;
        for (module, classifier) in [("minecraft-client-patched", ""), ("neoforge", "-client")] {
            let path = safe_join(
                &ctx.shared,
                Path::new(&format!(
                    "libraries/net/neoforged/{module}/{release}/{module}-{release}{classifier}.jar"
                )),
            )?;
            if path.is_file() {
                jars.push(path);
            }
        }
        if let Some(srg) = scoped(&ctx.shared, "net/minecraft/client", &d.game, "-srg.jar")? {
            jars.push(srg);
        }
    } else if forge {
        let patched = jar("client")?;
        if patched.is_file() {
            jars.push(patched);
        }
        if let Some(srg) = scoped(&ctx.shared, "net/minecraft/client", &d.game, "-srg.jar")? {
            jars.push(srg);
        }
        let universal = jar("universal")?;
        let handshake = "net/minecraftforge/network/HandshakeHandler";
        if universal.is_file()
            && ZipArchive::new(File::open(&universal)?)?
                .index_for_name(&format!("{handshake}.class"))
                .is_some()
        {
            properties.insert("forgeHandshakeSyncEnabled".into(), "true".into());
            targets.insert(handshake.into(), universal);
        }
    }
    jars.push(client.to_owned());
    let Some((path, names)) = data(&ctx.shared, &d.game, &d.loader)? else {
        return Ok(None);
    };
    let mut wanted = Vec::new();
    for (kind, keys) in [
        ("title", &["windowTitleClasses"][..]),
        ("movement", &["movementListenerClasses"][..]),
        ("common", &["movementListenerClasses"][..]),
        ("lan", &["lanShareScreenClasses"][..]),
        ("legacy_pause", &["pauseScreenClasses"][..]),
        (
            "policy",
            &["integratedServerClasses", "playerListClasses"][..],
        ),
        (
            "chunks",
            &[
                "chunkMapClasses",
                "trackedEntityClasses",
                "serverPlayerClasses",
            ][..],
        ),
        ("distance", &["chunkMapClasses"][..]),
        ("requested", &[][..]),
        (
            "discovery",
            &[
                "steamDiscoveryScreenClasses",
                "steamDiscoveryLanListClasses",
                "steamDiscoveryLanEntryClasses",
            ][..],
        ),
        ("skin", &["playerInfoClasses"][..]),
    ] {
        if kind == "discovery" && !matches!(transport, Some("0.3.2" | "0.3.4" | "0.3.8")) {
            continue;
        }
        if kind == "legacy_pause"
            && (!d.sharing
                || properties["lanPublishEnabled"] != "true"
                || !matches!(transport, Some("0.3.4" | "0.3.8"))
                || !names
                    .classes
                    .contains_key("net/minecraft/network/chat/TextComponent")
                || names
                    .members
                    .contains_key("net/minecraft/client/gui/screens/PauseScreen PLAYER_REPORTING"))
        {
            continue;
        }
        if kind == "policy" && (!d.sharing || properties["lanPublishEnabled"] != "true") {
            continue;
        }
        if kind == "common" && properties["guestMovementEnabled"] == "true" {
            continue;
        }
        let text = include_str!("mapped.properties").replace('\r', "");
        let rules = text.split("\n[").find_map(|group| {
            let (key, rows) = group.split_once("]\n")?;
            (key.trim_start_matches('[') == kind).then_some(rows)
        });
        if let Some(r) = rules
            && names.apply(r, properties).is_some()
        {
            if kind == "common" {
                let listener = properties["movementListenerClasses"].clone();
                let common = properties["singleplayerOwnerClasses"].clone();
                properties.insert(
                    "singleplayerOwnerClasses".into(),
                    format!("{listener},{common}"),
                );
            }
            if kind == "legacy_pause" {
                properties.insert(
                    "pauseLegacyTransportVersion".into(),
                    transport.unwrap_or_default().into(),
                );
            }
            if kind == "discovery" {
                properties.insert("steamDiscoveryMinecraftVersion".into(), d.game.clone());
                properties.insert(
                    "steamDiscoveryTransportVersion".into(),
                    transport.unwrap_or_default().into(),
                );
            }
            wanted.extend_from_slice(keys);
        }
    }
    for jar in jars {
        let archive = ZipArchive::new(File::open(&jar)?)?;
        for (key, values) in properties.iter().filter(|(k, _)| k.ends_with("Classes")) {
            for alias in values.split(',') {
                let name = alias.replace('.', "/");
                if archive.index_for_name(&format!("{name}.class")).is_none() {
                    continue;
                }
                sources.entry(name.clone()).or_insert_with(|| jar.clone());
                if wanted.contains(&key.as_str()) {
                    targets.entry(name).or_insert_with(|| jar.clone());
                }
            }
        }
    }
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Explicit read-only reference profiles and previous verification states"]
    fn mapped_aliases_match_reference() -> Result<()> {
        let shared = PathBuf::from(
            std::env::var_os("LM_RUNTIME_REFERENCE_SHARED").context("Missing reference path")?,
        );
        let mut discrepancies = Vec::new();
        for (version, forge, hash) in [("1.20.1", true, "0359ca4c"), ("1.21.1", false, "ba809b3b")]
        {
            let (_, names) = data(&shared, version, if forge { "forge" } else { "fabric" })?
                .context("Missing mapping")?;
            let base = shared.parent().unwrap().join("Components/configurations");
            let path = fs::read_dir(&base)?
                .filter_map(Result::ok)
                .find(|d| d.file_name().to_string_lossy().starts_with(hash))
                .context("Missing configuration")?
                .path();
            let expected = fs::read_dir(&path)?
                .filter_map(Result::ok)
                .filter_map(|p| json_file(&p.path().join("adapter-state.json"), 4 << 20).ok())
                .find(|d| {
                    d["schemaVersion"] == 16 && d["componentCatalogRevision"] == "components-3"
                })
                .context("Missing schema 16 reference")?;
            let mut props = Properties::new();
            for group in include_str!("mapped.properties")
                .replace('\r', "")
                .split("\n[")
            {
                let (kind, rows) = group.split_once("]\n").unwrap();
                if matches!(kind, "policy" | "legacy_pause")
                    || kind == "common" && props.contains_key("guestMovementEnabled")
                {
                    continue;
                }
                if names.apply(rows, &mut props).is_none() {
                    eprintln!(
                        "{version} missing {kind} at {:?}",
                        rows.lines()
                            .find(|line| names.apply(line, &mut Properties::new()).is_none())
                    );
                } else if kind == "common" {
                    let combined = format!(
                        "{},{}",
                        props["movementListenerClasses"], props["singleplayerOwnerClasses"]
                    );
                    props.insert("singleplayerOwnerClasses".into(), combined);
                }
            }
            for (key, value) in &props {
                if forge && matches!(key.as_str(), "windowTitleClasses" | "createTitleMethods") {
                    continue;
                }
                if expected["properties"][key] != *value {
                    discrepancies.push(format!(
                        "{version} {key} {value} != {}",
                        expected["properties"][key]
                    ));
                }
            }
            for key in [
                "lanPublishEnabled",
                "guestMovementEnabled",
                "steamDiscoveryEnabled",
                "playerInfoSkinEnabled",
                "perPlayerChunksEnabled",
                "windowTitleEnabled",
            ] {
                if expected["properties"][key] == "true" && !props.contains_key(key) {
                    discrepancies.push(format!("{version} {key}"));
                }
            }
        }
        ensure!(discrepancies.is_empty(), "{}", discrepancies.join("\n"));
        Ok(())
    }
    #[test]
    fn official_neo_classes_do_not_inherit_fabric_or_other_games_mappings() -> Result<()> {
        let root = OwnedPath::directory(std::env::current_exe()?.parent().unwrap(), "neo-names")?;
        let source = "net.minecraft.client.Minecraft -> a:\n    int width -> j\n    10:11:void join(net.minecraft.Data,int) -> s\nnet.minecraft.Data -> b:\n";
        let file = root
            .0
            .join("libraries/net/minecraft/client/1.21.1/client-1.21.1-mappings.txt");
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(&file, source)?;
        let foreign = root.0.join(
            "libraries/net/neoforged/neoform/1.21.10-99999/neoform-1.21.10-mappings-merged.txt",
        );
        fs::create_dir_all(foreign.parent().unwrap())?;
        fs::write(foreign, "foreign")?;
        let (mapping, names) =
            data(&root.0, "1.21.1", "neoforge")?.context("Missing Mojang names")?;
        assert_eq!(mapping, file);
        let mut p = Properties::new();
        names.apply("gameClasses client/Minecraft\nwidthFields client/Minecraft width\njoinMethods client/Minecraft join (net.minecraft.Data,int) descriptor",&mut p).unwrap();
        assert_eq!(p["gameClasses"], "net/minecraft/client/Minecraft,a");
        assert_eq!(p["widthFields"], "width,j");
        assert_eq!(p["joinMethods"], "join,s");
        assert_eq!(p["joinDescriptors"], "(Lnet/minecraft/Data;I)V,(Lb;I)V");
        assert!(data(&root.0, "1.21.1", "forge")?.is_none());
        Ok(())
    }
    #[test]
    fn composite_aliases_for_srg_and_intermediary() {
        let source = "net.minecraft.client.Minecraft -> a:\n    int width -> j\n    10:11:void join(net.minecraft.Data,int) -> s\nnet.minecraft.Data -> b:\n";
        for raw in [
            "tsrg2 left right\na x/Game\n\tj q\n\ts (Lb;I)V joinNow\nb x/Data\n",
            "v1\tofficial\tintermediary\nCLASS\ta\tx/Game\nCLASS\tb\tx/Data\nFIELD\ta\tI\tj\tq\nMETHOD\ta\t(Lb;I)V\ts\tjoinNow\n",
        ] {
            let names = Names::compose(source, &Table::read(raw).unwrap());
            let mut p = Properties::new();
            names.apply("gameClasses client/Minecraft\nwidthFields client/Minecraft width\njoinMethods client/Minecraft join (net.minecraft.Data,int) descriptor",&mut p).unwrap();
            assert_eq!(p["gameClasses"], "x/Game,a");
            assert_eq!(p["widthFields"], "q,j");
            assert_eq!(p["joinMethods"], "joinNow,s");
            assert_eq!(p["joinDescriptors"], "(Lx/Data;I)V,(Lb;I)V");
        }
    }
}
