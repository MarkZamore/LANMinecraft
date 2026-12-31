//! A helper can die before there is a game directory. Keep one atomic,
//! bounded incident per failure. Never archive its scratch directory.
use super::{Sanitizer, Utc, Uuid};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const LIMIT: u64 = 512 * 1024;
const KEEP: usize = 3;
const AGE: Duration = Duration::from_secs(7 * 86400);
const DIR: &str = "Logs/JavaTools";

#[derive(Serialize, Deserialize)]
struct Incident {
    pid: u32,
    summary: String,
    fatal: String,
    replay: String,
}

// Keep fatal error headers and stack frames. HotSpot also prints arbitrary
// memory contents, environment variables and the entire JVM command line.
fn excerpt(path: &Path, filter: &Sanitizer, kind: &str) -> io::Result<String> {
    let data = crate::report_logs::read_log(
        path,
        if kind == "console" {
            64 * 1024
        } else {
            128 * 1024
        },
    )?;
    // Fallback for legacy Windows encodings that can break exact profile matching.
    let profile =
        regex::Regex::new(r"(?i)[a-z]:[\\/]+users[\\/]+[^\\/\r\n]+").map_err(io::Error::other)?;
    let mut out = String::new();
    for line in data.lines() {
        let text = line.trim_start_matches(['#', ' ']);
        if line.len() > 8192
            || ["JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS"]
                .iter()
                .any(|key| line.contains(key))
            || [
                "Command Line:",
                "VM Arguments:",
                "jvm_args:",
                "java_command:",
                "java_class_path",
                "Picked up ",
                "NOTE: Picked up ",
                "Environment Variables:",
            ]
            .iter()
            .any(|p| text.starts_with(p))
        {
            continue;
        }
        let allowed = match kind {
            "fatal" => {
                line.starts_with('#')
                    || [
                        "Current thread",
                        "Native frames:",
                        "Java frames:",
                        "siginfo:",
                        "C  ",
                        "J  ",
                        "j  ",
                        "V  ",
                        "v  ",
                        "A  ",
                        "OS:",
                        "Time:",
                    ]
                    .iter()
                    .any(|p| line.starts_with(p))
            }
            "replay" => [
                "version ",
                "compile ",
                "ciMethod ",
                "ciInstanceKlass ",
                "JvmtiExport ",
            ]
            .iter()
            .any(|p| line.starts_with(p)),
            _ => true,
        };
        if allowed && let Some(clean) = filter.line(line) {
            let clean = profile.replace_all(&clean, "<USER_HOME>");
            if out.len() + clean.len() + 1 > 96 * 1024 {
                break;
            }
            out.push_str(&clean);
            out.push('\n');
        }
    }

    Ok(out)
}

pub fn save_java_failure(
    mc: &Path,
    scratch: &Path,
    stage: &str,
    pid: u32,
    status: &str,
) -> io::Result<String> {
    let filter = Sanitizer::new(mc)?;
    let read = |name: &str, kind: &str| {
        lm_io::safe_join(scratch, Path::new(name))
            .ok()
            .and_then(|path| excerpt(&path, &filter, kind).ok())
            .filter(|s| !s.is_empty())
    };
    let crash = |name: &str, kind: &str| {
        let file = format!("{name}_pid{pid}.log");
        read(&file, kind)
            .or_else(|| read(&format!("Temp/{file}"), kind))
            .unwrap_or_default()
    };
    let console = read("console.txt", "console").unwrap_or_default();
    let stage = filter.line(stage).unwrap_or_default();
    let mut incident = Incident {
        pid,
        summary: format!(
            "UTC: {}\nStage: {stage}\nPID: {pid}\nStatus: {status}\nstdout + stderr:\n{}",
            Utc::now().to_rfc3339(),
            if console.is_empty() {
                "[no available output]"
            } else {
                &console
            }
        ),
        fatal: crash("hs_err", "fatal"),
        replay: crash("replay", "replay"),
    };
    let personal = lm_io::safe_join(mc, Path::new("Personal")).map_err(io::Error::other)?;
    let dir = lm_io::safe_join(&personal, Path::new(DIR)).map_err(io::Error::other)?;
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("java-{}.json", Uuid::new_v4().simple()));
    let mut bytes = serde_json::to_vec(&incident)?;
    if bytes.len() as u64 > LIMIT {
        incident.replay.clear();
        incident.fatal.clear();
        bytes = serde_json::to_vec(&incident)?;
    }
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("Java log too large"));
    }
    lm_io::write_atomic(&path, &bytes).map_err(io::Error::other)?;
    prune(&personal);
    Ok(console
        .chars()
        .rev()
        .take(3000)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect())
}

fn recent(personal: &Path, cleanup: bool) -> Vec<PathBuf> {
    let Ok(dir) = lm_io::safe_join(personal, Path::new(DIR)) else {
        return vec![];
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return vec![];
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|n| n.strip_prefix("java-"))
            .and_then(|n| n.strip_suffix(".json"))
        else {
            continue;
        };
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if let Ok(path) = lm_io::safe_join(&dir, Path::new(&name))
            && let Ok(meta) = entry.metadata()
            && meta.is_file()
            && let Ok(time) = meta.modified()
        {
            files.push((time, path));
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    let cutoff = SystemTime::now() - AGE;
    files
        .into_iter()
        .enumerate()
        .filter_map(|(i, (time, path))| {
            if i < KEEP && time >= cutoff {
                return Some(path);
            }
            if cleanup {
                let _ = fs::remove_file(path);
            }
            None
        })
        .collect()
}
pub(super) fn prune(personal: &Path) {
    recent(personal, true);
}

pub(super) fn collect(
    personal: &Path,
    mut add: impl FnMut(&str, &str) -> io::Result<()>,
) -> io::Result<()> {
    for (index, path) in recent(personal, false).into_iter().enumerate() {
        let Ok(file) = File::open(path) else { continue };
        let Ok(item) = serde_json::from_reader::<_, Incident>(file.take(LIMIT)) else {
            continue;
        };
        let prefix = format!("jvm/tool-{}", index + 1);
        add(&format!("{prefix}.log"), &item.summary)?;
        for (name, text) in [("hs_err", item.fatal), ("replay", item.replay)] {
            if !text.is_empty() {
                add(&format!("{prefix}-{name}_pid{}.log", item.pid), &text)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_console_retention_and_bounded_excerpts() -> io::Result<()> {
        let mut root = crate::tests::Fixture::new();
        let personal = root.0.join("Personal");
        let dir = personal.join(DIR);
        let save = || save_java_failure(&root.0, &root.0, "preflight", 42, "0xc0000005");
        save()?;
        let mut found = false;
        collect(&personal, |name, text| {
            assert_eq!(name, "jvm/tool-1.log");
            assert!(
                text.contains("preflight")
                    && text.contains("0xc0000005")
                    && text.contains("[no available output]")
            );
            found = true;
            Ok(())
        })?;
        assert!(found);
        let path = recent(&personal, false).pop().unwrap();
        File::options()
            .write(true)
            .open(&path)?
            .set_modified(SystemTime::now() - AGE - Duration::from_secs(60))?;
        assert!(recent(&personal, false).is_empty());
        super::super::prune(&personal)?;
        assert!(!path.exists());
        let notes = dir.join("notes.json");
        fs::write(&notes, "keep")?;
        let console = root.0.join("console.txt");
        fs::write(
            &console,
            format!(
                "{}C:\\Users\\private-name\\file\ncustom: JDK_JAVA_OPTIONS=private-args\nlast line\n",
                "chunk\n".repeat(24000)
            ),
        )?;
        for _ in 0..=KEEP {
            assert!(save()?.ends_with("last line\n"));
        }
        assert_eq!(fs::read_dir(&dir)?.count(), KEEP + 1);
        assert_eq!(fs::read_to_string(&notes)?, "keep");
        for path in recent(&personal, false) {
            root.1.push(path.strip_prefix(&root.0).unwrap().into());
            assert!(path.metadata()?.len() <= LIMIT);
            assert!(!fs::read_to_string(&path)?.contains("private-"));
        }
        for path in [
            "console.txt",
            "Personal/Logs/JavaTools/notes.json",
            "Personal/Logs/JavaTools",
            "Personal/Logs",
            "Personal",
        ] {
            root.1.push(path.into());
        }
        Ok(())
    }
}
