use super::*;
const PRESET: &str = "launcher/controls-preset.txt";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PresetStatus {
    pub has_preset: bool,
    pub is_applied: bool,
    pub first_difference: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preset {
    pub sha256: String,
    pub entries: Vec<(String, String)>,
}
/// A confirmation only authorizes the displayed pack, bindings and input.
pub struct PresetRequest {
    pack: String,
    preset: Preset,
    options: Option<String>,
}

fn options_hash(file: &Path) -> Result<Option<String>> {
    if file.try_exists()? {
        Ok(Some(sha(&read(file, LIMIT)?)))
    } else {
        Ok(None)
    }
}
fn mapping(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.strip_prefix("key_")?.split_once(':')?;
    (!key.is_empty()
        && key == key.trim()
        && !value.is_empty()
        && !value.contains(char::is_whitespace))
    .then_some((key, value))
}
fn spec(line: &str) -> &str {
    line.split_once("  #").map_or(line, |(s, _)| s).trim()
}
fn newline(s: &str) -> &'static str {
    if s.contains("\r\n") { "\r\n" } else { "\n" }
}
fn text(path: &Path) -> Result<String> {
    Ok(String::from_utf8(read(path, LIMIT)?)?
        .trim_start_matches('\u{feff}')
        .to_owned())
}
impl Preset {
    pub fn parse(s: &str) -> Result<Self> {
        let mut entries = vec![];
        let mut names = HashSet::new();
        for (i, line) in s
            .trim_start_matches('\u{feff}')
            .lines()
            .map(spec)
            .enumerate()
        {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (k, v) =
                mapping(line).with_context(|| format!("Неверное назначение, строка {}", i + 1))?;
            ensure!(names.insert(k), "Повтор назначения {k}");
            entries.push((k.to_owned(), v.to_owned()));
        }
        ensure!(!entries.is_empty(), "Пустой пресет");
        Ok(Self {
            sha256: sha(s.as_bytes()),
            entries,
        })
    }
    pub fn merge(&self, options: &str) -> (String, usize) {
        let wanted: HashMap<_, _> = self.entries.iter().map(|(k, v)| (k.as_str(), v)).collect();
        let mut seen = HashSet::new();
        let mut lines = vec![];
        let mut changes = 0;
        let mut last = None;
        for line in options.trim_end_matches(['\r', '\n']).lines() {
            if let Some((key, value)) = mapping(line) {
                if !seen.insert(key) {
                    changes += 1;
                    continue;
                }
                last = Some(lines.len() + 1);
                if let Some(new) = wanted.get(key)
                    && new.as_str() != value
                {
                    changes += 1;
                    lines.push(format!("key_{key}:{new}"));
                    continue;
                }
            }
            lines.push(line.to_owned());
        }
        let new: Vec<_> = self
            .entries
            .iter()
            .filter(|(k, _)| !seen.contains(k.as_str()))
            .map(|(k, v)| format!("key_{k}:{v}"))
            .collect();
        changes += new.len();
        if changes == 0 {
            return (options.into(), 0);
        }
        let pos = last.unwrap_or(lines.len());
        lines.splice(pos..pos, new);
        let nl = newline(options);
        let mut s = lines.join(nl);
        if !s.is_empty() && (options.is_empty() || options.ends_with('\n')) {
            s.push_str(nl);
        }
        (s, changes)
    }
}

impl Library {
    fn preset(&self, path: &str) -> Result<Option<Preset>> {
        if let Some(v) = self
            .previews
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(path)
        {
            return Ok(v.clone());
        }
        let root = self.pack(path)?;
        let file = under(&root, PRESET)?;
        if !file.is_file()
            || Receipt::read(&root)?
                .is_some_and(|r| r.has_complete_launcher_paths && !r.files.contains_key(PRESET))
        {
            return Ok(None);
        }
        Ok(Preset::parse(&text(&file)?).ok())
    }
    pub async fn refresh_preset(
        &self,
        catalog: &Catalog,
        path: &str,
        http: &Http,
        cancel: &AtomicBool,
    ) -> Result<bool> {
        let Some(source) = self.source(catalog, path)? else {
            return Ok(false);
        };
        let manifest = self
            .preview_manifest(&source, catalog.find(path), http, cancel)
            .await?;
        let before = self.preset(path)?;
        let root = self.pack(path)?;
        let planned = if let Some(preset) = manifest.files.iter().find(|f| eq(&f.path, PRESET)) {
            let stage = Stage::new(&self.dir("Personal/Temp")?)?;
            let file = if preset.matches(&root)? {
                under(&root, PRESET)?
            } else {
                let asset = manifest
                    .assets
                    .iter()
                    .find(|a| contains(&a.covers, PRESET))
                    .context("Нет источника пресета")?;
                ensure!(asset.size_bytes <= LIMIT);
                let job = sync::Job {
                    http,
                    source: &source,
                    cancel,
                    progress: &|_| {},
                };
                job.download(&stage.0, &manifest, &[asset], &|_| {}).await?;
                under(&stage.0, &format!("payload/{PRESET}"))?
            };
            let parsed = Preset::parse(&text(&file)?)?;
            if Receipt::read(&root)?.is_none()
                && !under(&root, PENDING)?.exists()
                && !under(&root, DESCRIPTOR)?.exists()
            {
                let local = under(&root, PRESET)?;
                if !local.exists() {
                    replace_file(&file, &local, false)?;
                }
            }
            Some(parsed)
        } else {
            None
        };
        let changed = planned != before;
        self.previews
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(path.into(), planned);
        Ok(changed)
    }
    pub fn preset_status(&self, path: &str) -> Result<PresetStatus> {
        let Some(preset) = self.preset(path)? else {
            return Ok(PresetStatus::default());
        };
        let file = under(&self.instance(path)?, "options.txt")?;
        let difference = match text(&file) {
            Ok(s) => {
                let current: HashMap<_, _> = s.lines().filter_map(mapping).collect();
                preset
                    .entries
                    .iter()
                    .find(|(k, v)| {
                        current
                            .get(k.as_str())
                            .map_or(current.is_empty(), |value| *value != v)
                    })
                    .map(|(k, _)| k.clone())
            }
            Err(_) => Some("options.txt".into()),
        };
        Ok(PresetStatus {
            has_preset: true,
            is_applied: difference.is_none(),
            first_difference: difference,
        })
    }
    pub fn preset_request(&self, path: &str) -> Result<PresetRequest> {
        Ok(PresetRequest {
            pack: path.to_owned(),
            preset: self.preset(path)?.context("Нет пресета управления")?,
            options: options_hash(&under(&self.instance(path)?, "options.txt")?)?,
        })
    }
    pub fn apply_preset(&self, request: PresetRequest) -> Result<usize> {
        let path = &request.pack;
        let _lease = self.lease(path)?;
        self.stopped(path)?;
        let root = self.pack(path)?;
        let preset = self.preset(path)?.context("Нет пресета управления")?;
        let options = under(&self.instance(path)?, "options.txt")?;
        ensure!(
            request.preset == preset,
            "Пресет управления изменился. Откройте его заново."
        );
        let original = if options.try_exists()? {
            let bytes = read(&options, LIMIT)?;
            ensure!(
                request.options == Some(sha(&bytes)),
                "Настройки игры изменились. Подтвердите замену заново."
            );
            String::from_utf8(bytes)?
                .trim_start_matches('\u{feff}')
                .to_owned()
        } else {
            ensure!(request.options.is_none(), "Файл настроек был удалён.");
            initial(
                &root,
                &Descriptor::from_dir(&root)
                    .map(|d| d.minecraft_version)
                    .unwrap_or_default(),
            )?
        };
        let (next, n) = preset.merge(&original);
        if n != 0 || !options.exists() {
            fs::create_dir_all(options.parent().unwrap())?;
            ensure!(
                options_hash(&options)? == request.options,
                "Файл настроек изменился до записи."
            );
            write_atomic(&options, next.as_bytes())?;
        }
        Ok(n)
    }
}

fn language(version: &str) -> &'static str {
    let mut numbers = version.split(['.', '-']).map(|n| n.parse::<u32>());
    if numbers.next() == Some(Ok(1)) && numbers.next().is_some_and(|n| n.is_ok_and(|n| n < 11)) {
        "ru_RU"
    } else {
        "ru_ru"
    }
}
fn initial(root: &Path, version: &str) -> Result<String> {
    let mut s = String::new();
    for path in [
        "config/yosbr/options.txt",
        "configureddefaults/options.txt",
        "config/defaultoptions/options.txt",
    ] {
        let p = under(root, path)?;
        if p.is_file() {
            let data = text(&p)?;
            let nl = newline(&data);
            for line in data.lines() {
                if line
                    .split_once(':')
                    .is_some_and(|(k, _)| k.trim() == "lang")
                    || (path.contains("defaultoptions") && line.starts_with("key_"))
                {
                    continue;
                }
                s.push_str(line);
                s.push_str(nl);
            }
            break;
        }
    }
    s.push_str(&format!("lang:{}{}", language(version), newline(&s)));
    Ok(s)
}

fn resources(game: &Path, s: &str, lines: &mut Vec<String>) -> Result<Option<String>> {
    let marker = under(game, ".resourcepacks-applied")?;
    let previous = if marker.exists() {
        text(&marker)?
    } else {
        String::new()
    };
    let offered: Vec<_> = previous
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pack:"))
        .collect();
    let unmark = |s: &str| s.trim_start_matches(['!', '?', '-']).trim().to_owned();
    let mut entries = vec![];
    let mut marked = vec![];
    for raw in s
        .lines()
        .map(spec)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        let mut flags = String::new();
        let mut v = raw;
        while v.starts_with(['!', '?', '-']) {
            if !flags.contains(&v[..1]) {
                flags.push_str(&v[..1]);
            }
            v = v[1..].trim_start();
        }
        if !v.is_empty() {
            marked.push(format!("{flags}{v}"));
            entries.push((v, flags));
        }
    }
    let data = sha(marked.join("\n").as_bytes())
        + "\n"
        + &marked
            .iter()
            .map(|s| format!("pack:{s}\n"))
            .collect::<String>();
    for key in ["resourcePacks:", "incompatibleResourcePacks:"] {
        let idx = lines.iter().position(|line| line.starts_with(key));
        let current = match idx {
            Some(i) => serde_json::from_str::<Vec<String>>(&lines[i][key.len()..])?,
            None => vec![],
        };
        let mut next = current.clone();
        next.retain(|item| {
            !offered.iter().any(|v| unmark(v) == *item) && !entries.iter().any(|(v, _)| *v == item)
        });
        for ((entry, flags), form) in entries.iter().zip(&marked) {
            let enabled = if key.starts_with("incompatible") {
                flags.contains('!')
            } else if !flags.contains(['-', '?']) {
                true
            } else if offered.contains(&form.as_str()) {
                current.iter().any(|s| s == entry)
            } else {
                !flags.contains('-')
            };
            if enabled {
                next.push((*entry).into());
            }
        }
        if current != next {
            let line = format!("{key}{}", serde_json::to_string(&next)?);
            if let Some(idx) = idx {
                lines[idx] = line
            } else {
                lines.push(line);
            }
        }
    }
    Ok((data != previous).then_some(data))
}
pub(super) fn defaults(
    pack: &Path,
    game: &Path,
    d: &Descriptor,
    receipt: Option<&Receipt>,
) -> Result<()> {
    let metadata = |name: &str| -> Result<Option<String>> {
        let rel = format!("launcher/{name}.txt");
        let path = under(pack, &rel)?;
        if !path.is_file() || receipt.is_some_and(|r| !r.files.contains_key(&rel)) {
            return Ok(None);
        }
        Ok(Some(text(&path)?))
    };
    let options = under(game, "options.txt")?;
    let exists = options.is_file();
    let s = if exists {
        text(&options)?
    } else {
        initial(game, &d.minecraft_version)?
    };
    let (clean, count) = Preset::default().merge(&s);
    let mut lines: Vec<_> = clean.lines().map(str::to_string).collect();
    let before = lines.clone();
    let options_default = metadata("options-default")?.unwrap_or_default();
    let mut seen = HashSet::new();
    let lang = format!("lang:{}", language(&d.minecraft_version));
    for line in std::iter::once(lang.as_str()).chain(options_default.lines().map(str::trim)) {
        if line.starts_with('#') {
            continue;
        }
        let held = line.starts_with('!');
        let Some((k, v)) = line.trim_start_matches('!').split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        if k.is_empty() || v.is_empty() || !seen.insert(k) {
            continue;
        }
        if let Some(found) = lines
            .iter_mut()
            .find(|l| l.split_once(':').is_some_and(|(key, _)| key.trim() == k))
        {
            if held || (k == "lang" && found.trim_end().ends_with(':')) {
                *found = format!("{k}:{v}");
            }
        } else {
            lines.push(format!("{k}:{v}"));
        }
    }
    let marker = if let Some(s) = metadata("resourcepacks-default")? {
        resources(game, &s, &mut lines)?
    } else {
        None
    };
    if !exists || count > 0 || before != lines {
        let nl = newline(&s);
        write_atomic(&options, (lines.join(nl) + nl).as_bytes())?;
    }
    if let Some(marker) = marker {
        write_atomic(&under(game, ".resourcepacks-applied")?, marker.as_bytes())?;
    }
    if let Some(data) = metadata("map-reset")? {
        let hash = sha(data.trim().as_bytes());
        let marker = under(game, ".minimap-reset")?;
        if text(&marker).unwrap_or_default().trim() != hash {
            for cache in ["xaero/world-map", "journeymap/data"] {
                let path = under(game, cache)?;
                if path.is_dir() {
                    remove_plain_tree(game, &path)?;
                }
            }
            write_atomic(&marker, (hash + "\r\n").as_bytes())?;
        }
    }
    Ok(())
}
