//! Demand-driven snapshots. The short lease also expires after a launcher crash.
use super::*;
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    io::Read,
    net::IpAddr,
};

fn bounded(dir: &Path, file: &str) -> Option<String> {
    let mut text = String::new();
    fs::File::open(safe_join(dir, Path::new(file)).ok()?)
        .ok()?
        .take(16385)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= 16384).then_some(text)
}
fn fields<const N: usize>(line: &str) -> Option<[&str; N]> {
    line.split('\t').collect::<Vec<_>>().try_into().ok()
}
fn fresh(stamp: &str, now: i64) -> bool {
    stamp
        .parse::<i64>()
        .is_ok_and(|v| v <= now && now.abs_diff(v) <= 4000)
}
fn number(field: &str) -> Option<i64> {
    field
        .parse()
        .ok()
        .filter(|n| (-1..=1_i64 << 40).contains(n))
}
fn speed(b: i64) -> String {
    if b < 0 {
        "—".into()
    } else {
        format!("{:.2}", b as f64 / 125000.)
    }
}
#[derive(Default)]
struct Latency {
    stamp: i64,
    samples: VecDeque<i64>,
}
impl Latency {
    fn add(&mut self, stamp: i64, ping: i64) -> (i64, i64, i64) {
        if stamp > self.stamp && ping >= 0 {
            if stamp - self.stamp > 5000 {
                self.samples.clear();
            }
            self.stamp = stamp;
            self.samples.push_back(ping);
            if self.samples.len() > 30 {
                self.samples.pop_front();
            }
        }
        let n = self.samples.len() as i64;
        if n == 0 {
            return (-1, -1, -1);
        }
        let max = *self.samples.iter().max().unwrap();
        let jitter = if n > 1 {
            self.samples
                .iter()
                .zip(self.samples.iter().skip(1))
                .map(|(a, b)| (b - a).abs())
                .sum::<i64>()
                / (n - 1)
        } else {
            -1
        };
        (self.samples.iter().sum::<i64>() / n, max, jitter)
    }
}
#[derive(Default)]
struct Snapshot {
    latency: HashMap<(u64, u32), Latency>,
    rows: Vec<(u64, String)>,
    log: VecDeque<String>,
    paths: HashMap<(IpAddr, IpAddr), String>,
}
impl Snapshot {
    fn route(&mut self, local: IpAddr, remote: IpAddr) -> String {
        if self.paths.len() >= 64 {
            return "Локальная сеть".into();
        }
        self.paths
            .entry((local, remote))
            .or_insert_with(|| {
                let Some(a) = crate::net_adapters::list()
                    .unwrap_or_default()
                    .into_iter()
                    .find(|a| a.ip == local)
                else {
                    return "Локальная сеть".into();
                };
                format!(
                    "{} · {}",
                    a.name,
                    crate::net_path::detect(&a.name, local, remote)
                )
            })
            .clone()
    }
    fn parse(&mut self, dir: &Path, text: &str, now: i64) -> Option<()> {
        let mut lines = text.lines();
        let [stamp, tps, mspt] = fields(lines.next()?)?;
        if !fresh(stamp, now) {
            return None;
        }
        let (tps, mspt) = (number(tps)?, number(mspt)?);
        if tps >= 0 && mspt >= 0 {
            let note = if tps < 1800 || mspt > 50000 {
                " · Сервер не успевает обрабатывать тики"
            } else {
                ""
            };
            self.rows.push((
                0,
                format!(
                    "Мир · {:.1} TPS · {:.1} мс/тик{note}",
                    tps as f64 / 100.,
                    mspt as f64 / 1000.
                ),
            ));
        }
        for line in lines.take(32) {
            let Some([peer, conn, role, mode, tx, rx, ping, pending, queue]) = fields(line) else {
                continue;
            };
            let (Ok(id), Ok(conn)) = (peer.parse::<lm_steam::SteamId>(), conn.parse::<u32>())
            else {
                continue;
            };
            let [
                Some(tx),
                Some(rx),
                Some(mut ping),
                Some(mut pending),
                Some(queue),
            ] = [tx, rx, ping, pending, queue].map(number)
            else {
                continue;
            };
            let mut reconnect = -1;
            let mut retrans = -1;
            let mut tcp_us = -1;
            let mut sample = stamp.parse::<i64>().ok()?;
            let mut route = String::from("Steam");
            let label = match mode {
                "steam" => "Пинг",
                "direct" => {
                    route = "Локальная сеть".into();
                    ping = -1;
                    pending = -1;
                    if let Some(data) = bounded(dir, &format!("direct-{id}.tsv"))
                        && let Some([time, local, remote, delay, bytes, retries, repeated, rtt]) =
                            fields(data.trim_end()).or_else(|| {
                                let [t, l, r, d, b, n, x] = fields(data.trim_end())?;
                                Some([t, l, r, d, b, n, x, "-1"])
                            })
                        && fresh(time, now)
                        && let (Ok(local), Ok(remote), Some(delay), Some(bytes), Some(retries)) = (
                            local.parse(),
                            remote.parse(),
                            number(delay),
                            number(bytes),
                            number(retries),
                        )
                    {
                        route = self.route(local, remote);
                        tcp_us = number(rtt).unwrap_or(-1);
                        ping = delay;
                        pending = bytes;
                        reconnect = retries;
                        sample = time.parse().ok()?;
                        retrans = number(repeated).unwrap_or(-1);
                    }
                    "Подтверждение"
                }
                _ => continue,
            };
            let other = match role {
                "host" => "Гость",
                "guest" => "Хост",
                _ => continue,
            };
            let mut row = format!(
                "{other} · {route}\nПриём {} · Отправка {} Мбит/с",
                speed(rx),
                speed(tx)
            );
            if self.latency.len() > 128 {
                self.latency.clear();
            }
            let (avg, max, jitter) = self
                .latency
                .entry((id.get(), conn))
                .or_default()
                .add(sample, ping);
            let mut metrics = vec![];
            if tcp_us > 0 {
                metrics.push(format!("RTT TCP {:.1} мс", tcp_us as f64 / 1000.));
            }
            if ping >= 0 {
                metrics.push(format!("{label} {ping} мс"))
            }
            if jitter >= 0 {
                metrics.push(format!(
                    "Средняя {avg} мс · Максимум {max} мс · Колебания {jitter} мс"
                ))
            }
            if retrans >= 0 {
                metrics.push(format!("Повторно TCP {retrans} Б"))
            }
            if pending >= 0 {
                metrics.push(format!("{} Б в очереди", pending))
            }
            if queue >= 0 && mode == "steam" {
                metrics.push(format!("{} мс в очереди", queue / 1000))
            }
            if reconnect > 0 {
                metrics.push(format!("Переподключений {reconnect}"))
            }
            if !metrics.is_empty() {
                row.push('\n');
                row.push_str(&metrics.join(" · "))
            }
            if pending > 524288 || queue > 250000 {
                row.push_str("\nВозможна перегрузка канала.")
            } else if (ping > 200 && mode == "steam") || tcp_us > 200_000 {
                // LAN acknowledgements can wait for the next one-second heartbeat.
                row.push_str("\nПовышенная задержка.")
            }
            self.rows.push((id.get(), row));
            let record = json!({
                "mode":mode,"tx":tx,"rx":rx,"ping":ping,"pending":pending,
                "tps100":tps,"msptUs":mspt,"queueUs":queue,"avgPing":avg,
                "maxPing":max,"jitter":jitter,"reconnects":reconnect,"retransBytes":retrans,"tcpRttUs":tcp_us
            });
            self.log.push_back(record.to_string() + "\n");
            if self.log.len() > 120 {
                self.log.pop_front();
            }
        }
        Some(())
    }
}

impl Controller {
    pub(super) fn watch_network(&mut self, open: bool) {
        if let Some(old) = self.watch.take() {
            old.store(false, Ordering::Release)
        }
        self.model.network.diagnostics.clear();
        if !open || self.closing {
            return;
        }
        let active = Arc::new(AtomicBool::new(true));
        self.watch = Some(active.clone());
        let mc = self.mc.clone();
        let tx = self.tx.clone();
        self.workers.spawn(async move {
            let _watch = crate::direct::monitoring(true);
            let mut state = Snapshot::default();
            let mut last = None;
            let mut flush = Instant::now();
            while active.load(Ordering::Acquire) {
                let root = mc.clone();
                let save = Instant::now() >= flush;
                if save {
                    flush = Instant::now() + Duration::from_secs(5);
                }
                let Ok(next) = tokio::task::spawn_blocking(move || {
                    state.rows.clear();
                    let now = chrono::Utc::now().timestamp_millis();
                    for dir in lm_steam::notices::live_sessions(&root) {
                        if let Ok(file) = safe_join(&dir, Path::new("network.request")) {
                            let _ = write_atomic(&file, (now + 4000).to_string().as_bytes());
                        }
                        if let Some(data) = bounded(&dir, "network.tsv") {
                            state.parse(&dir, &data, now);
                        }
                    }
                    let count = state.rows.iter().filter(|(id, _)| *id != 0).count();
                    if count > 0 {
                        state
                            .rows
                            .insert(0, (0, format!("Игровых соединений — {count}")));
                    }
                    if (save || state.log.len() == count)
                        && !state.log.is_empty()
                        && let Ok(file) = safe_join(&root, Path::new("Personal/Logs/network.log"))
                    {
                        let _ = write_atomic(
                            &file,
                            state.log.iter().cloned().collect::<String>().as_bytes(),
                        );
                    }
                    state
                })
                .await
                else {
                    return;
                };
                state = next;
                if last.as_ref() != Some(&state.rows) {
                    let rows = state.rows.clone();
                    last = Some(rows.clone());
                    let token = active.clone();
                    tx.post(move |app| {
                        if token.load(Ordering::Acquire) {
                            app.model.network.diagnostics = rows
                                .into_iter()
                                .map(|(id, row)| {
                                    if id != 0
                                        && let Some(peer) =
                                            app.peers.iter().find(|p| p.id.get() == id)
                                    {
                                        format!("{} · {row}", peer.name())
                                    } else {
                                        row
                                    }
                                })
                                .collect();
                        }
                        Ok(())
                    });
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            if !state.log.is_empty()
                && let Ok(file) = safe_join(&mc, Path::new("Personal/Logs/network.log"))
            {
                let _ = tokio::task::spawn_blocking(move || {
                    write_atomic(&file, state.log.into_iter().collect::<String>().as_bytes())
                })
                .await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn watch_network_reads_only_the_live_session_and_stops_on_collapse() -> Result<()> {
        use windows_sys::Win32::{
            Foundation::FILETIME,
            System::Threading::{GetCurrentProcess, GetProcessTimes},
        };
        let profile = super::super::tests::Profile::create("Живая сеть")?;
        let (mut app, rx) = load_controller(
            &profile.0,
            &profile.0,
            &profile.0.join("background.png"),
            true,
            true,
            crate::startup::StartupTrace::begin(),
        )?;
        let mut start = FILETIME::default();
        let (mut end, mut kernel, mut user) = (start, start, start);
        // SAFETY: current process pseudo-handle, four distinct writable FILETIMEs.
        assert_ne!(
            unsafe {
                GetProcessTimes(
                    GetCurrentProcess(),
                    &mut start,
                    &mut end,
                    &mut kernel,
                    &mut user,
                )
            },
            0
        );
        let ticks = ((i64::from(start.dwHighDateTime) << 32) | i64::from(start.dwLowDateTime))
            + 504_911_232_000_000_000;
        let mut dirs = vec![];
        for n in [0, 1] {
            let dir = app
                .mc
                .join("Launcher/NoticeOverlay/Sessions")
                .join(format!("{n:032x}"));
            fs::create_dir_all(&dir)?;
            fs::write(
                dir.join("session.json"),
                json!({"ProcessId":std::process::id(),"StartedUtcTicks":ticks+n}).to_string(),
            )?;
            fs::write(
                dir.join("network.tsv"),
                format!(
                    "{}\t1900\t22000\n76561198000000001\t10\tguest\tsteam\t2000\t1000\t42\t100\t1024\n",
                    chrono::Utc::now().timestamp_millis()
                ),
            )?;
            dirs.push(dir);
        }
        assert_eq!(
            lm_steam::notices::live_sessions(&app.mc),
            vec![dirs[0].clone()]
        );
        app.action(Action::WatchNetwork(true))?;
        let task =
            tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(10))).await??;
        task(&mut app)?;
        assert!(
            app.model
                .network
                .diagnostics
                .iter()
                .any(|s| s.contains("42 мс"))
        );
        assert!(dirs[0].join("network.request").exists());
        assert!(!dirs[1].join("network.request").exists());
        let record = fs::read_to_string(app.mc.join("Personal/Logs/network.log"))?;
        assert!(record.contains("steam") && !record.contains("76561198"));
        let token = app.watch.clone().unwrap();
        app.action(Action::WatchNetwork(false))?;
        assert!(!token.load(Ordering::Acquire) && app.model.network.diagnostics.is_empty());
        Ok(())
    }
    #[test]
    fn direct_sample_links_to_current_peer_and_hides_addresses() -> Result<()> {
        let profile = super::super::tests::Profile::create("Диагностика")?;
        let path = profile.0.join("direct-76561198000000001.tsv");
        fs::write(&path, "2000\t192.0.2.1\t192.0.2.2\t951\t100\t3\t185\n")?;
        let mut s = Snapshot::default();
        s.paths.insert(
            ("192.0.2.1".parse()?, "192.0.2.2".parse()?),
            "Radmin VPN".to_owned(),
        );
        s.parse(
            &profile.0,
            "2000\t-1\t-1\n76561198000000001\t10\tguest\tdirect\t2000\t1000\t-1\t-1\t-1\n",
            2100,
        )
        .unwrap();
        let row = &s.rows[0].1;
        for part in ["Radmin VPN", "951 мс", "185 Б", "Переподключений 3"] {
            assert!(row.contains(part));
        }
        assert!(!row.contains("Повышенная задержка"));
        assert!(!s.log[0].contains("192.0.") && !s.log[0].contains("76561198"));
        for (us, label, warning) in [(3400, "3.4", false), (245000, "245.0", true)] {
            fs::write(
                &path,
                format!("2000\t192.0.2.1\t192.0.2.2\t951\t100\t3\t185\t{us}\n"),
            )?;
            s.parse(
                &profile.0,
                "2000\t-1\t-1\n76561198000000001\t10\tguest\tdirect\t2000\t1000\t-1\t-1\t-1\n",
                2100,
            )
            .unwrap();
            let row = &s.rows.last().unwrap().1;
            assert!(row.contains(&format!("RTT TCP {label} мс")));
            assert_eq!(row.contains("Повышенная задержка"), warning);
        }
        Ok(())
    }
    #[test]
    fn latency_ignores_duplicate_or_missing_samples() {
        let mut stats = Latency::default();
        assert_eq!(stats.add(1000, 35), (35, 35, -1));
        assert_eq!(stats.add(1000, 90), (35, 35, -1));
        assert_eq!(stats.add(2000, 45), (40, 45, 10));
        assert_eq!(stats.add(3000, -1), (40, 45, 10));
        assert_eq!(stats.add(9000, 22), (22, 22, -1));
    }
    #[test]
    fn hybrid_status_expires_and_redacts() {
        let mut s = Snapshot::default();
        let input = "1000\t1500\t67890\n76561198000000001\t17\thost\tsteam\t100\t200\t211\t47\t500000\n76561198000000002\t18\thost\tdirect\t217\t157\t-1\t-1\t-1\n";
        assert!(s.parse(Path::new("missing"), input, 5001).is_none());
        assert!(s.rows.is_empty());
        s.parse(Path::new("missing"), input, 1001).unwrap();
        assert_eq!(s.log.len(), 2);
        assert!(!s.log.iter().any(|r| r.contains("76561198")));
        for word in ["TPS", "перегрузка", "Steam", "Локальная сеть", "211 мс"]
        {
            assert!(s.rows.iter().any(|(_, r)| r.contains(word)))
        }
    }
}
