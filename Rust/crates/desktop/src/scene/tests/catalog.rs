use super::*;
use serde_json::Value;
use std::path::Path;

fn node(m: &Value) -> ModNode {
    ModNode {
        name: m["name"].as_str().unwrap().into(),
        url: m["websiteUrl"].as_str().map(str::to_owned),
        version: m["version"].as_str().unwrap_or("").into(),
        children: vec![],
    }
}

fn sort(list: &mut [ModNode]) {
    list.sort_by(|a, b| lm_packs::compare(&a.name, &b.name));
}

/// Verify the whole seed, including tied rows and names outside the viewport.
pub(super) fn verify_order(run: &Path) {
    let path = run.join("order.json");
    if !path.is_file() {
        eprintln!("No order.json from CaptureDialogs, skipping independent ICU check");
        return;
    }
    let expected: std::collections::BTreeMap<String, Vec<usize>> =
        serde_json::from_reader(std::fs::File::open(path).unwrap()).unwrap();
    let seed = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Program/LibrarySeed");
    let mut verified = 0;
    let mut archives = 0;
    for entry in std::fs::read_dir(seed).unwrap() {
        let file = entry.unwrap().path();
        if file.extension().is_none_or(|s| s != "zip") {
            continue;
        }
        let name = file.file_name().unwrap().to_str().unwrap();
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&file).unwrap()).unwrap();
        let json: Value = serde_json::from_reader(zip.by_name("library.json").unwrap()).unwrap();
        let mods = json["mods"].as_array().unwrap();
        let mut row_numbers: Vec<usize> = (0..mods.len()).collect();
        row_numbers.sort_by(|&a, &b| {
            lm_packs::compare(
                mods[a]["name"].as_str().unwrap(),
                mods[b]["name"].as_str().unwrap(),
            )
        });
        assert_eq!(row_numbers, expected[name], "{name}");
        verified += row_numbers.len();
        archives += 1;
    }
    assert_eq!(archives, expected.len());
    assert!(verified > 0);
    eprintln!("Matched .NET CurrentCultureIgnoreCase for {verified} names in {archives} archives");
}
fn nodes(mods: &[Value], parent: &Value) -> Vec<ModNode> {
    let mut nodes: Vec<_> = mods
        .iter()
        .filter(|m| m["isLibrary"] == false && m["parentId"] == *parent)
        .map(|m| ModNode {
            children: nodes(mods, &m["id"]),
            ..node(m)
        })
        .collect();
    sort(&mut nodes);
    nodes
}
fn library(mods: &[Value]) -> Vec<ModNode> {
    let mut list = Vec::<ModNode>::new();
    let mut items = mods
        .iter()
        .filter(|m| m["isLibrary"] == true)
        .map(node)
        .collect::<Vec<_>>();
    sort(&mut items);
    for item in items {
        if let Some(root) = list
            .iter_mut()
            .find(|other| item.url.is_some() && item.url == other.url)
        {
            root.children.push(item);
        } else {
            list.push(item);
        }
    }
    list
}
fn card(seed: &Path, entry: &Value) -> Card {
    let id = entry["legacyId"].as_str().unwrap();
    let mut zip =
        zip::ZipArchive::new(std::fs::File::open(seed.join(format!("{id}.zip"))).unwrap()).unwrap();
    let json: Value = serde_json::from_reader(zip.by_name("library.json").unwrap()).unwrap();
    let mut preview = Vec::new();
    zip.by_name("preview.jpg")
        .unwrap()
        .read_to_end(&mut preview)
        .unwrap();
    let mods = json["mods"].as_array().unwrap();
    let count = mods.iter().filter(|m| m["isLibrary"] == false).count();
    let loader = match json["loader"].as_str().unwrap() {
        "neoforge" => "NeoForge",
        "forge" => "Forge",
        s => s,
    };
    let requirements = match entry["requirementsLevel"].as_str().unwrap() {
        "low" => Requirements::Low,
        "high" => Requirements::High,
        _ => Requirements::Medium,
    };
    Card {
        id: id.into(),
        group: entry["libraryGroup"].as_str().unwrap().into(),
        name: json["name"].as_str().unwrap().into(),
        version: format!(
            "Minecraft {} {loader} ({count} модов)",
            json["minecraftVersion"].as_str().unwrap()
        ),
        summary: json["summary"].as_str().unwrap().into(),
        description: json["description"]
            .as_str()
            .unwrap()
            .lines()
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" "),
        requirements,
        preview: preview.into(),
        mods_title: "Моды".into(),
        groups: vec![(String::new(), nodes(mods, &Value::Null))],
        libraries: library(mods),
        ..Default::default()
    }
}

fn grouped(card: &mut Card) {
    let sample = |id: &str, name: &str| ModNode {
        name: name.into(),
        url: Some(format!("https://example.org/projects/{id}")),
        ..Default::default()
    };
    card.version = "Minecraft 1.21.1 NeoForge (5 модов)".into();
    card.mods_title = "Добавленные моды (Остальные в All The Mods 9)".into();
    let mut first = sample(
        "visual",
        "A long mod name that wraps to another line in a normal mod column",
    );
    first.children.push(sample(
        "child",
        "An addon with a separate official project link",
    ));
    card.groups = vec![
        ("Зрелищные".into(), vec![first]),
        ("Аниме".into(), vec![sample("anime", "An anime mod")]),
        ("Хоррор".into(), vec![sample("horror", "A horror mod")]),
        (
            "Дополнительные".into(),
            vec![sample("extra", "An additional mod")],
        ),
    ];
    card.playtime = "27 часов 5 минут".into();
    card.libraries.clear();
}

pub(super) fn setup(m: &mut Model, root: &Path, profile: &str) {
    let seed = root.join("LibrarySeed");
    let json: Value =
        serde_json::from_slice(&std::fs::read(seed.join("catalog.json")).unwrap()).unwrap();
    let packs = json["packs"].as_array().unwrap();
    let mut cards: Vec<Card> = packs.iter().map(|p| card(&seed, p)).collect();
    match profile {
        "base" => cards.truncate(1),
        "modules" => cards.retain(|c| c.libraries.iter().any(|node| !node.children.is_empty())),
        "grouped" => {
            grouped(&mut cards[0]);
            let mut extra = cards[0].clone();
            extra.id = "measure-5".into();
            cards.push(extra);
            m.total_playtime = "135 часов 25 минут".into();
        }
        _ => unreachable!(),
    }
    assert!(!cards.is_empty());
    m.library = cards.into();
}
