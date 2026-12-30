//! Only process-local console output can prove a native allocation refusal.
//! A game log may still be the previous session's until the new game rotates it.
use regex::Regex;
use std::{
    fmt,
    sync::OnceLock,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryIssue {
    Native,
    Heap(u32),
}
impl MemoryIssue {
    pub fn heading(self) -> &'static str {
        match self {
            Self::Native => "Недостаточно оперативной памяти",
            Self::Heap(_) => "Игре не хватило памяти",
        }
    }
    pub(crate) fn start_failure(e: std::io::Error) -> anyhow::Error {
        let native = matches!(e.raw_os_error(), Some(8 | 14 | 1455));
        let error = anyhow::Error::from(e);
        if native {
            error.context(Self::Native)
        } else {
            error
        }
    }
    pub(crate) fn detect(console: &str, log: &str, heap: u32) -> Option<Self> {
        let lower = console.to_ascii_lowercase();
        if ((lower.contains("os::commit_memory(") || lower.contains("native memory allocation ("))
            && lower.contains("failed"))
            || lower.contains(
                "there is insufficient memory for the java runtime environment to continue",
            )
            || lower.contains("dos error/errno=1455")
            || lower.contains("could not reserve enough space for")
        {
            Some(Self::Native)
        } else if console.contains("OutOfMemoryError") || log.contains("OutOfMemoryError") {
            Some(Self::Heap(heap))
        } else {
            None
        }
    }
}
impl std::error::Error for MemoryIssue {}
impl fmt::Display for MemoryIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Native => write!(
                f,
                "Возможно, предыдущий сеанс игры ещё не завершился или память занята другими приложениями. Попробуйте запустить игру ещё раз."
            ),
            Self::Heap(heap) => {
                if heap == 0 {
                    write!(f, "Игре не хватило памяти. ")?;
                } else {
                    write!(f, "Игре не хватило памяти: ей выделено {heap} ГБ. ")?;
                }
                write!(
                    f,
                    "Мир не пострадал - игра закрылась, не успев предложить открыть его без модов."
                )
            }
        }
    }
}

/// Read past the final stack trace, but never past a newer timestamped game
/// message other than the loader's own "Clearing ModLoader".
pub(crate) fn main_finished(log: &str) -> bool {
    static PATTERNS: OnceLock<Option<(Regex, Regex, Regex)>> = OnceLock::new();
    let Some((entry, closed, cleared)) = PATTERNS.get_or_init(|| {
        let prefix = r"^\[\d{2}:\d{2}:\d{2}\] ";
        let info = format!(r"{prefix}\[[^\]\[]+/INFO\](?: \[[\w.$]+\])?: ");
        Some((
            Regex::new(prefix).ok()?,
            Regex::new(&format!(r"{info}Closing FML Loader [0-9a-f]+$")).ok()?,
            Regex::new(&format!(r"{info}Clearing ModLoader$")).ok()?,
        ))
    }) else {
        return false;
    };
    log.lines()
        .rev()
        .find(|s| entry.is_match(s) && !cleared.is_match(s))
        .is_some_and(|s| closed.is_match(s))
}

#[derive(Default)]
pub(crate) struct ShutdownGuard(Option<Instant>);
impl ShutdownGuard {
    const GAME_WATCHDOG: Duration = Duration::from_secs(15);
    const GRACE: Duration = Duration::from_secs(5);

    pub fn ready(&mut self, now: Instant, no_window: bool, main_finished: bool) -> bool {
        if !no_window || !main_finished {
            self.0 = None;
            return false;
        }
        now.saturating_duration_since(*self.0.get_or_insert(now))
            >= Self::GAME_WATCHDOG + Self::GRACE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_refusal_takes_priority_over_a_stale_heap_error() {
        for line in [
            "OpenJDK warning: os::commit_memory(0x400000000, 17179869184, 0) failed",
            "# Native memory allocation (mmap) failed to map 17179869184 bytes",
            "# There is insufficient memory for the Java Runtime Environment to continue.",
            "DOS error/errno=1455",
            "Could not reserve enough space for 16777216KB object heap",
            "NATIVE MEMORY ALLOCATION (MALLOC) FAILED",
        ] {
            assert_eq!(
                MemoryIssue::detect(line, "java.lang.OutOfMemoryError", 4),
                Some(MemoryIssue::Native)
            );
        }
        let stale = "Native memory allocation (mmap) failed. DOS error/errno=1455";
        for line in [
            "Could not create the Java Virtual Machine.",
            "INFO: run id=1455",
            "Unrecognized VM option",
            "",
        ] {
            assert_eq!(MemoryIssue::detect(line, stale, 4), None);
        }
        for code in [1455, 8, 14, 2, 5, 193, 0, 1450] {
            let error = MemoryIssue::start_failure(std::io::Error::from_raw_os_error(code));
            assert_eq!(
                error.downcast_ref::<MemoryIssue>().is_some(),
                matches!(code, 8 | 14 | 1455)
            );
            assert!(error.downcast_ref::<std::io::Error>().is_some());
        }
    }
    #[test]
    fn heap_errors_retain_the_actual_player_setting() {
        for (out, log) in [
            (
                "Terminating due to java.lang.OutOfMemoryError: Java heap space",
                "",
            ),
            (
                "",
                "[Render thread/ERROR]: java.lang.OutOfMemoryError: Java heap space",
            ),
        ] {
            let issue = MemoryIssue::detect(out, log, 7).unwrap();
            assert_eq!(issue, MemoryIssue::Heap(7));
            assert!(issue.to_string().contains("7 ГБ"));
        }
    }
    #[test]
    fn fml_shutdown_requires_the_exact_last_loader_message() {
        let closed = "[20:35:24] [Render thread/INFO]: Closing FML Loader 4d770bcd";
        let cleared = "[20:35:24] [Render thread/INFO]: Clearing ModLoader";
        assert!(main_finished(&format!(
            "{closed}\r\n{cleared}\r\nException in thread \"Client shutdown watchdog #1\"\n\tat java.base"
        )));
        assert!(main_finished(
            "[20:35:24] [Render thread/INFO] [net.neoforged.fml.loading.FMLLoader]: Closing FML Loader 4d770bcd"
        ));
        for line in [
            "",
            cleared,
            "[20:35:23] [Render thread/INFO]: Stopping!",
            "[20:35:23] [Render thread/INFO]: [CHAT] <Bob> ]: Closing FML Loader 4d770bcd",
            "[20:35:23] [Render thread/INFO]: [CHAT] <Bob> [20:35:24] [Render thread/INFO]: Closing FML Loader 4d770bcd",
        ] {
            assert!(!main_finished(line));
        }
        assert!(!main_finished(&format!(
            "{closed}\n{cleared}\n[21:02:11] [main/INFO]: Loading Minecraft 26.2"
        )));
        assert!(!main_finished(&format!(
            "{closed}\n[20:35:25] [Render thread/INFO]: [CHAT] ]: Clearing ModLoader"
        )));
    }
    #[test]
    fn a_window_or_lost_log_evidence_restarts_the_complete_grace_period() {
        let start = Instant::now();
        let mut state = ShutdownGuard::default();
        let at = |s| start + Duration::from_secs(s);
        assert!(!state.ready(at(0), true, true));
        assert!(!state.ready(at(15), true, true));
        assert!(!state.ready(at(20), false, true));
        assert!(!state.ready(at(25), true, true));
        assert!(!state.ready(at(45), true, false));
        assert!(!state.ready(at(50), true, true));
        assert!(!state.ready(at(69), true, true));
        assert!(state.ready(at(70), true, true));
    }
}
