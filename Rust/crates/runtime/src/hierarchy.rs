//! Tiny v1 declares inherited methods on the interface or superclass only.
//! Resolve that lineage from the selected client JAR, without loading game code.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Read,
    path::Path,
};
use zip::ZipArchive;
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self
            .0
            .split_at_checked(n)
            .context("Incomplete Java class")?;
        self.0 = tail;
        Ok(head)
    }
    fn short(&mut self) -> Result<usize> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into()?) as usize)
    }
}
fn parents(bytes: &[u8]) -> Result<Vec<String>> {
    let mut r = Reader(bytes);
    ensure!(r.take(4)? == b"\xca\xfe\xba\xbe");
    r.take(4)?;
    let count = r.short()?;
    let mut names = vec![None; count];
    let mut classes = vec![0; count];
    let mut i = 1;
    while i < count {
        match r.take(1)?[0] {
            1 => {
                let size = r.short()?;
                names[i] = std::str::from_utf8(r.take(size)?).ok();
            }
            7 => classes[i] = r.short()?,
            3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => {
                r.take(4)?;
            }
            5 | 6 => {
                r.take(8)?;
                i += 1;
            }
            8 | 16 | 19 | 20 => {
                r.take(2)?;
            }
            15 => {
                r.take(3)?;
            }
            _ => bail!("Unknown class pool entry"),
        }
        i += 1;
    }
    r.take(4)?;
    let base = r.short()?;
    let count = r.short()?;
    let mut supers = Vec::new();
    for i in 0..=count {
        let index = if i == 0 { base } else { r.short()? };
        if let Some(&Some(name)) = classes.get(index).and_then(|n| names.get(*n)) {
            supers.push(name.to_owned());
        }
    }
    Ok(supers)
}

pub(super) fn load(
    path: &Path,
    owners: impl IntoIterator<Item = String>,
) -> Result<HashMap<String, Vec<String>>> {
    let mut archive = ZipArchive::new(File::open(path)?)?;
    let mut direct = HashMap::new();
    let mut result = HashMap::new();
    for class in owners {
        let mut seen = HashSet::new();
        let mut queue = vec![class.clone()];
        let mut i = 0;
        while i < queue.len() {
            let next = queue[i].clone();
            if !direct.contains_key(&next) {
                let mut bytes = Vec::new();
                if let Ok(item) = archive.by_name(&format!("{next}.class")) {
                    ensure!(item.size() <= 8 << 20);
                    item.take(8 << 20).read_to_end(&mut bytes)?;
                }
                direct.insert(
                    next.clone(),
                    if bytes.is_empty() {
                        Vec::new()
                    } else {
                        parents(&bytes)?
                    },
                );
            }
            for parent in &direct[&next] {
                if seen.insert(parent.clone()) {
                    queue.push(parent.clone());
                }
            }
            ensure!(queue.len() < 1024);
            i += 1;
        }
        result.insert(class, queue);
    }
    Ok(result)
}
