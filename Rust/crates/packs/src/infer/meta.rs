use super::*;

fn strings(v: &Value) -> Result<Vec<&str>> {
    if let Some(s) = v.as_str() {
        return Ok(vec![s]);
    }
    let arr = v.as_array().context("Ожидался список версий")?;
    ensure!((1..=128).contains(&arr.len()));
    arr.iter()
        .map(|v| v.as_str().context("Ожидалась версия"))
        .collect()
}
fn fabric(v: &Value) -> Result<Choice> {
    ensure!(v.is_object() && v.get("schemaVersion").is_none_or(|s| s == 1));
    let mut c = Choice::new("fabric");
    if let Some(obj) = v.get("depends") {
        ensure!(obj.is_object());
    }
    for key in ["minecraft", "fabricloader"] {
        ensure!(
            v["breaks"].get(key).is_none(),
            "Для исключающих зависимостей нужен portable-pack.json"
        );
        if let Some(value) = v["depends"].get(key) {
            let terms = strings(value)?.join(" || ");
            if key == "minecraft" {
                c.mc.push(terms)
            } else {
                c.loader.push(terms)
            }
        }
    }
    Ok(c)
}
fn forge(s: &str, default: &'static str) -> Result<Choice> {
    let v: toml::Value = toml::from_str(s)?;
    let mut c = Choice::new(default);
    let language = v.get("modLoader").and_then(|v| v.as_str());
    c.low = language == Some("lowcodefml");
    if matches!(language, Some("javafml" | "lowcodefml"))
        && let Some(range) = v.get("loaderVersion")
    {
        c.fml = Some(range.as_str().context("Неверное ограничение FML")?.into());
    }
    let mut fork = None;
    if let Some(deps) = v.get("dependencies").and_then(|v| v.as_table()) {
        for dep in deps.values().filter_map(|v| v.as_array()).flatten() {
            let id = dep
                .get("modId")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if !matches!(id, "minecraft" | "forge" | "neoforge") {
                continue;
            }
            if let Some(kind) = dep.get("type") {
                match kind.as_str() {
                    Some("required" | "optional") => {}
                    Some("discouraged") => continue,
                    _ => bail!("Неизвестная зависимость {id}"),
                }
            }
            ensure!(dep.get("mandatory").is_none_or(toml::Value::is_bool));
            let value = dep
                .get("versionRange")
                .map_or(Some("*"), toml::Value::as_str)
                .context("Не задан диапазон")?
                .to_owned();
            if id == "minecraft" {
                c.mc.push(value)
            } else {
                ensure!(
                    fork.replace(id).is_none_or(|old| old == id),
                    "Одновременно требуются Forge и NeoForge"
                );
                if id == "neoforge" {
                    c.family = "neoforge"
                }
                c.loader.push(value)
            }
        }
    }
    Ok(c)
}

fn quilt_ranges(v: &Value) -> Result<Vec<Vec<String>>> {
    if let Some(s) = v.as_str() {
        return Ok(vec![vec![if Version::new(s).is_ok() {
            format!("^{s}")
        } else {
            s.into()
        }]]);
    }
    let (all, entries) = if let Some(a) = v.as_array() {
        (false, a)
    } else {
        let obj = v.as_object().context("Неизвестная зависимость Quilt")?;
        ensure!(obj.len() == 1);
        let (op, list) = obj.iter().next().unwrap();
        ensure!(matches!(op.as_str(), "all" | "any"));
        (op == "all", list.as_array().context("Нет версий")?)
    };
    ensure!((1..=128).contains(&entries.len()));
    let mut out = if all { vec![Vec::new()] } else { vec![] };
    for child in entries {
        let next = quilt_ranges(child)?;
        if all {
            ensure!(out.len() * next.len() <= 128);
            out = out
                .iter()
                .flat_map(|a| next.iter().map(move |b| [a.clone(), b.clone()].concat()))
                .collect()
        } else {
            out.extend(next);
            ensure!(out.len() <= 128);
        }
    }
    Ok(out)
}
fn quilt_dep(v: &Value) -> Result<Vec<Choice>> {
    if let Some(arr) = v.as_array() {
        let mut choices = vec![];
        for child in arr {
            choices.extend(quilt_dep(child)?);
            ensure!(choices.len() <= 128);
        }
        ensure!(
            !choices.is_empty() && !choices.iter().any(Choice::empty),
            "Неоднозначные зависимости Quilt"
        );
        return Ok(choices);
    }
    let id = v
        .as_str()
        .or_else(|| v["id"].as_str())
        .context("Нет идентификатора Quilt")?
        .rsplit(':')
        .next()
        .unwrap();
    if !matches!(id, "minecraft" | "quilt_loader" | "fabricloader") {
        return Ok(vec![Choice::new("quilt")]);
    }
    ensure!(v.get("unless").is_none());
    let mut choices = vec![];
    for ranges in quilt_ranges(v.get("versions").unwrap_or(&json!("*")))? {
        let mut c = Choice::new("quilt");
        match id {
            "minecraft" => c.mc = ranges,
            "quilt_loader" => c.loader = ranges,
            _ => c.fabric = ranges,
        }
        choices.push(c);
    }
    Ok(choices)
}

fn quilt(v: &Value) -> Result<Vec<Choice>> {
    ensure!(v.get("schema_version").is_none_or(|s| s == 1) && v["quilt_loader"].is_object());
    let loader = &v["quilt_loader"];
    let mut options = vec![Choice::new("quilt")];
    if let Some(breaks) = loader.get("breaks") {
        for exclusion in breaks.as_array().context("Неверный список исключений")?
        {
            ensure!(quilt_dep(exclusion)?.iter().all(Choice::empty));
        }
    }
    if let Some(deps) = loader.get("depends") {
        for item in deps
            .as_array()
            .context("Неверный список зависимостей Quilt")?
        {
            let next = quilt_dep(item)?;
            ensure!(options.len() * next.len() <= 128);
            let mut combined = vec![];
            for a in options {
                for b in &next {
                    let mut c = a.clone();
                    c.mc.extend(b.mc.clone());
                    c.loader.extend(b.loader.clone());
                    c.fabric.extend(b.fabric.clone());
                    combined.push(c);
                }
            }
            options = combined;
        }
    }
    Ok(options)
}
fn legacy(v: &Value) -> Result<Choice> {
    let mut c = Choice::new("forge");
    let list = v.get("modList").unwrap_or(v);
    for item in list
        .as_array()
        .map_or(std::slice::from_ref(list), Vec::as_slice)
    {
        ensure!(item.is_object());
        if let Some(s) = item["mcversion"].as_str()
            && !s.is_empty()
        {
            c.mc.push(s.into());
        }
        for key in ["dependencies", "requiredMods"] {
            let Some(deps) = item.get(key) else { continue };
            if deps.as_array().is_some_and(Vec::is_empty) {
                continue;
            }
            for term in strings(deps)?
                .into_iter()
                .flat_map(|s| s.split(';'))
                .map(str::trim)
            {
                if term.starts_with("before:") || term.starts_with("after:") {
                    continue;
                }
                let term = term.rsplit(':').next().unwrap_or_default();
                let (id, r) = term.split_once('@').unwrap_or((term, "*"));
                if eq(id, "minecraft") {
                    c.mc.push(r.into())
                } else if eq(id, "forge") {
                    c.loader.push(r.into())
                }
            }
        }
    }
    Ok(c)
}

pub(super) fn read_jar(path: &Path, digest: &str, cache: &metadata::Cache) -> Result<Vec<Choice>> {
    let mut zip = zip::ZipArchive::new(File::open(path)?)?;
    ensure!(zip.len() <= 100000);
    // Reuse the opened JAR during detection, but only refuse at Play.
    cache.lookup(digest, || metadata::inspect(&mut zip));
    let mut seen = HashSet::new();
    let mut choices = vec![];
    let mut neutral = false;
    let mut active = false;
    let mut old = None;
    for i in 0..zip.len() {
        let f = zip.by_index_raw(i)?;
        let name = f.name()?.to_ascii_lowercase();
        if name == "meta-inf/coremods.json" || name.starts_with("meta-inf/services/") {
            active = true;
        }
        if !matches!(
            &*name,
            "meta-inf/mods.toml"
                | "meta-inf/neoforge.mods.toml"
                | "fabric.mod.json"
                | "quilt.mod.json"
                | "mcmod.info"
                | "meta-inf/manifest.mf"
        ) {
            continue;
        }
        ensure!(seen.insert(name.clone()) && f.size() <= 2 << 20);
        drop(f);
        let mut s = String::new();
        zip.by_index(i)?
            .take((2 << 20) + 1)
            .read_to_string(&mut s)?;
        ensure!(s.len() <= 2 << 20);
        let s = s.trim_start_matches('\u{feff}');
        match name.as_str() {
            "meta-inf/mods.toml" => choices.push(forge(s, "forge")?),
            "meta-inf/neoforge.mods.toml" => choices.push(forge(s, "neoforge")?),
            "fabric.mod.json" => choices.push(fabric(&serde_json::from_str(s)?)?),
            "quilt.mod.json" => choices.extend(quilt(&serde_json::from_str(s)?)?),
            "mcmod.info" => old = Some(s.to_owned()),
            _ => {
                let mut fields = HashMap::new();
                let mut last = String::new();
                for line in s.lines().take_while(|s| !s.is_empty()) {
                    if let Some(rest) = line.strip_prefix(' ') {
                        let value: &mut String =
                            fields.get_mut(&last).context("Неверное поле манифеста")?;
                        value.push_str(rest);
                        continue;
                    }
                    let Some((k, v)) = line.split_once(':') else {
                        active = true;
                        break;
                    };
                    last = k.to_lowercase();
                    if fields.insert(last.clone(), v.trim().to_owned()).is_some() {
                        active = true;
                    }
                }
                neutral = fields.get("fmlmodtype").is_some_and(|s| eq(s, "library"));
                active |= [
                    "fmlcoreplugin",
                    "fmlcoreplugincontainsfmlmod",
                    "forceloadasmod",
                    "tweakclass",
                    "premain-class",
                    "agent-class",
                    "launcher-agent-class",
                    "mixinconfigs",
                    "mixinconnector",
                    "fmlat",
                ]
                .iter()
                .any(|k| fields.contains_key(*k));
            }
        }
    }
    if choices.is_empty()
        && let Some(s) = old
    {
        choices.push(legacy(&serde_json::from_str(&s)?)?);
    }
    ensure!(
        !choices.is_empty() || neutral && !active,
        "Не удалось подтвердить платформу JAR. Укажите portable-pack.json."
    );
    for c in &choices {
        for range in c.mc.iter().chain(&c.loader).chain(&c.fabric).chain(&c.fml) {
            Version::new("0.0.0")?.accepts(range)?;
        }
    }
    Ok(choices)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fabric_and_quilt_ranges_and_exclusions() -> Result<()> {
        let f = fabric(&json!({"schemaVersion":1,"depends":{
            "minecraft":["1.19.x", ">=1.20.1 <1.21"],"fabricloader":"^0.15.0"
        }}))?;
        assert!(all(&Version::new("1.20.1")?, &f.mc));
        assert!(!all(&Version::new("1.21")?, &f.mc));
        assert!(all(&Version::new("0.15.1")?, &f.loader));
        assert!(!all(&Version::new("0.16.0")?, &f.loader));
        assert!(fabric(&json!({"breaks":{"minecraft":"1.19"}})).is_err());
        let options = quilt(&json!({"quilt_loader":{"depends":[
            {"id":"minecraft","versions":{"all":[">=1.19",{"any":["~1.20.1","~1.21.3"]}]}},
            {"id":"quilt_loader","versions":">=0.21.0"},
            {"id":"fabricloader","versions":"0.14.1"}
        ]}}))?;
        assert_eq!(options.len(), 2);
        assert!(all(&Version::new("1.20.5")?, &options[0].mc));
        assert!(!all(&Version::new("1.21.2")?, &options[1].mc));
        assert!(all(&Version::new("1.21.3")?, &options[1].mc));
        assert!(all(&Version::new("0.14.8")?, &options[1].fabric));
        assert!(!all(&Version::new("0.20.3")?, &options[0].loader));
        assert!(!f.eligible(&options, "quilt"));
        assert!(f.eligible(&[], "quilt"));
        assert!(quilt(&json!({"quilt_loader":{"breaks":["minecraft"]}})).is_err());
        Ok(())
    }
    #[test]
    fn forge_metadata_requires_compatible_fml_and_unambiguous_fork() -> Result<()> {
        let toml = r#"modLoader = "javafml"
loaderVersion = "[47,48)"
[[dependencies.example]]
modId="minecraft"
versionRange="[1.20.1,1.21)"
[[dependencies.example]]
modId="forge"
versionRange="[47.2,)"
"#;
        let c = forge(toml, "forge")?;
        assert!(all(&Version::new("1.20.1")?, &c.mc));
        assert!(all(&Version::new("47.4.0")?, &c.loader));
        assert!(c.fml_accepts(&Version::new("47.4.0")?)?);
        assert!(!c.fml_accepts(&Version::new("48.0.0")?)?);
        let mut exact = c.clone();
        exact.fml = Some("[48.2]".into());
        assert!(exact.fml_accepts(&Version::new("48.2")?).is_err());
        assert!(
            forge(
                &format!("{toml}\n[[dependencies.example]]\nmodId='neoforge'"),
                "forge"
            )
            .is_err()
        );
        let neo = forge("modLoader='lowcodefml'\nloaderVersion='[4,)'", "neoforge")?;
        assert!(neo.fml_accepts(&Version::new("4.0")?)?);
        assert!(neo.fml_accepts(&Version::new("12.0")?)?);
        assert!(neo.fml_accepts(&Version::new("6.0")?).is_err());
        let old = legacy(
            &json!({"modList":[{"mcversion":"1.7.10","dependencies":["required-after:Forge@[10.13.4,)"]}]}),
        )?;
        assert_eq!(old.mc, ["1.7.10"]);
        assert!(all(&Version::new("10.13.4.1614")?, &old.loader));
        assert!(!all(&Version::new("10.13.3")?, &old.loader));
        Ok(())
    }
    #[test]
    fn invalid_upper_bound_and_unparsed_terms_never_qualify() -> Result<()> {
        let version = Version::new("1.20.1")?;
        assert!(version.accepts("(,1.19],[1.20.1,1.20.4)")?);
        assert!(!version.accepts("[1.20.0,1.20.1)")?);
        for invalid in [
            "[1.21,1.19)",
            "1.x.2",
            "[1.2,3",
            "* || nonsense",
            "[1.20.1],",
            "",
        ] {
            assert!(version.accepts(invalid).is_err(), "{invalid}");
        }
        assert!(Version::new("0.12.0-beta.10")? > Version::new("0.12.0-beta.2")?);
        assert!(Version::new("0.12.0-beta.10")? < Version::new("0.12.0")?);
        Ok(())
    }
}
