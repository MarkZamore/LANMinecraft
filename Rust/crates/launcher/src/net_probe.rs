//! One opt-in check between two Steam friends. Only the offer crosses Steam.
//! All measurements use the game TLS transport and the chosen local address.
//! Dropping either future closes its sockets; no transfer worker survives it.
use crate::{
    direct::{Channel, Endpoint},
    net_adapters::Adapter,
};
use anyhow::{Context, Result, ensure};
use std::{net::SocketAddr, ptr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{Instant, timeout_at},
};
use windows_sys::Win32::{
    Foundation::NO_ERROR,
    NetworkManagement::IpHelper::GetBestInterfaceEx,
    Networking::WinSock::{AF_INET, AF_INET6, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_INET},
};

const LIMIT: Duration = Duration::from_secs(20);
const BYTES: usize = 4 * 1024 * 1024;
const BLOCK: usize = 32 * 1024;
const MAX_OFFER: usize = 4096;
const EXPIRED: &str = "Время проверки сети истекло.";

pub(crate) struct Host {
    endpoint: Endpoint,
    adapter: Adapter,
    until: Instant,
    extended: bool,
}

/// Call only after consent. Deliver the return string on the private peer
/// stream, never in diagnostics, and then immediately await Host::run.
pub(crate) async fn host(adapter: &Adapter, extended: bool) -> Result<(Host, String)> {
    let until = Instant::now() + LIMIT;
    timeout_at(until, async {
        check_adapter(adapter).await?;
        let (mut host, offer) = listen(adapter, until).await?;
        host.extended = extended;
        Ok((
            host,
            if extended {
                format!("LMP2:{offer}")
            } else {
                offer
            },
        ))
    })
    .await
    .context(EXPIRED)?
}

async fn check_adapter(adapter: &Adapter) -> Result<()> {
    let current = adapter.clone();
    tokio::task::spawn_blocking(move || current.check()).await?
}

async fn listen(adapter: &Adapter, until: Instant) -> Result<(Host, String)> {
    let (endpoint, offer) = Endpoint::host(SocketAddr::new(adapter.ip, 0)).await?;
    ensure!(offer.len() <= MAX_OFFER, "Слишком большой ответ проверки");
    Ok((
        Host {
            endpoint,
            adapter: adapter.clone(),
            until,
            extended: false,
        },
        offer,
    ))
}

impl Host {
    pub(crate) async fn run(self) -> Result<String> {
        timeout_at(self.until, async {
            let channel = self
                .endpoint
                .open()
                .await
                .context("Нет соединения с другом")?;
            measure(channel, &self.adapter, true, self.extended).await
        })
        .await
        .context(EXPIRED)?
    }
}

pub(crate) async fn guest(adapter: &Adapter, offer: &str) -> Result<String> {
    timeout_at(Instant::now() + LIMIT, async {
        check_adapter(adapter).await?;
        connect(adapter, offer).await
    })
    .await
    .context(EXPIRED)?
}

async fn connect(adapter: &Adapter, offer: &str) -> Result<String> {
    ensure!(
        offer.len() <= MAX_OFFER && offer.is_ascii(),
        "Неверный ответ проверки сети"
    );
    let enhanced = offer.strip_prefix("LMP2:");
    let offer = enhanced.unwrap_or(offer);
    let endpoint = Endpoint::guest(SocketAddr::new(adapter.ip, 0), offer)
        .context("Проверьте, что оба игрока выбрали адреса одной версии IP.")?;
    let Endpoint::Guest { peer, .. } = &endpoint else {
        unreachable!()
    };
    // Do not try a different interface or follow a default gateway if a VPN
    // was selected but its route isn't active.
    check_route(adapter, *peer)?;
    let channel = endpoint
        .open()
        .await
        .context("Не удалось подключиться к другу")?;
    measure(channel, adapter, false, enhanced.is_some()).await
}

fn check_route(adapter: &Adapter, peer: SocketAddr) -> Result<()> {
    ensure!(
        peer.port() >= 1024 && interface(peer)? == adapter.index,
        "Нет маршрута к другу через выбранный адаптер."
    );
    Ok(())
}

fn address(peer: SocketAddr) -> SOCKADDR_INET {
    match peer {
        SocketAddr::V4(addr) => {
            let mut ipv4 = SOCKADDR_IN {
                sin_family: AF_INET,
                sin_port: addr.port().to_be(),
                ..Default::default()
            };
            ipv4.sin_addr.S_un.S_addr = u32::from_ne_bytes(addr.ip().octets());
            SOCKADDR_INET { Ipv4: ipv4 }
        }
        SocketAddr::V6(addr) => {
            let mut ipv6 = SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                sin6_port: addr.port().to_be(),
                ..Default::default()
            };
            ipv6.sin6_addr.u.Byte = addr.ip().octets();
            ipv6.Anonymous.sin6_scope_id = addr.scope_id();
            SOCKADDR_INET { Ipv6: ipv6 }
        }
    }
}
// File transfers must never try arbitrary destinations through the default route.
pub(crate) fn file_interface(peer: SocketAddr) -> Result<u32> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetBestRoute2, MIB_IPFORWARD_ROW2};
    let dest = address(peer);
    let mut route = MIB_IPFORWARD_ROW2::default();
    let mut source = SOCKADDR_INET::default();
    // SAFETY: all input/output structures live for this synchronous call.
    let status = unsafe {
        GetBestRoute2(
            ptr::null(),
            0,
            ptr::null(),
            &dest,
            0,
            &mut route,
            &mut source,
        )
    };
    ensure!(
        status == NO_ERROR && route.InterfaceIndex != 0 && route.DestinationPrefix.PrefixLength > 0,
        "Нет прямого маршрута"
    );
    Ok(route.InterfaceIndex)
}
fn interface(peer: SocketAddr) -> Result<u32> {
    let dest = address(peer);
    let mut index = 0;
    // SAFETY: the address and its family match, and both pointers remain
    // valid for this synchronous read of the Windows routing table.
    let status = unsafe { GetBestInterfaceEx(ptr::from_ref(&dest).cast(), &mut index) };
    ensure!(status == NO_ERROR && index != 0, "Нет маршрута к другу.");
    Ok(index)
}

async fn measure(mut io: Channel, adapter: &Adapter, host: bool, extended: bool) -> Result<String> {
    let tcp = io.get_ref().0;
    ensure!(tcp.local_addr()?.ip() == adapter.ip, "Сеть изменилась.");
    check_route(adapter, tcp.peer_addr()?)?;
    // Version the diagnostic exchange independently of the game stream.
    let prefix = if extended { b"LMP2" } else { b"LMP1" };
    io.write_all(prefix).await?;
    io.flush().await?;
    let mut header = [0; 4];
    io.read_exact(&mut header).await?;
    ensure!(&header == prefix, "Несовместимая версия проверки.");
    let mut samples = vec![Duration::ZERO; if extended { 11 } else { 5 }];
    let (mut upload, mut download) = (Rate::default(), Rate::default());
    for (sender, marker) in [(false, 0x35), (true, 0x72)] {
        let sending = sender == host;
        for (i, sample) in samples.iter_mut().enumerate() {
            let ping = marker + i as u8;
            if sending {
                let start = Instant::now();
                io.write_u8(ping).await?;
                io.flush().await?;
                ensure!(io.read_u8().await? == ping, "Неверный ответ проверки.");
                *sample = start.elapsed();
            } else {
                ensure!(io.read_u8().await? == ping, "Неверный запрос проверки.");
                io.write_u8(ping).await?;
                io.flush().await?;
            }
        }
        let rate = transfer(&mut io, sending, marker, extended).await?;
        if sending {
            upload = rate;
        } else {
            download = rate;
        }
    }
    Ok(summary(&mut samples, &upload, &download, extended))
}

#[derive(Default)]
struct Rate {
    bytes: usize,
    elapsed: Duration,
    peak: f64,
    loaded_us: Option<u32>,
    retries: Option<u32>,
}

fn mbps(bytes: usize, elapsed: Duration) -> f64 {
    bytes as f64 * 8. / elapsed.as_secs_f64().max(1e-6) / 1_000_000.
}

impl Rate {
    fn average(&self) -> f64 {
        mbps(self.bytes, self.elapsed)
    }

    fn record(&mut self, bytes: usize, elapsed: Duration) {
        self.bytes += bytes;
        self.elapsed += elapsed;
        self.peak = self.peak.max(mbps(bytes, elapsed));
    }

    fn sample(&mut self, io: &Channel) {
        use std::os::windows::io::AsRawSocket;
        if let Some(info) = crate::direct::tcp_info(io.get_ref().0.as_raw_socket()) {
            if info.RttUs > 0 && info.RttUs != u32::MAX {
                self.loaded_us = self.loaded_us.max(Some(info.RttUs));
            }
            self.retries = Some(info.BytesRetrans);
        }
    }
}

// Both sides derive every size locally. A peer can stop but cannot request
// more than 256 KiB + ... + 16 MiB. Slow paths need fewer rounds.
async fn transfer(io: &mut Channel, sending: bool, marker: u8, extended: bool) -> Result<Rate> {
    let mut rate = Rate::default();
    let block = vec![marker; BLOCK];
    let mut input = vec![0; BLOCK];
    for round in 0..if extended { 7 } else { 1 } {
        let bytes = if extended {
            (256 * 1024) << round
        } else {
            BYTES
        };
        if round > 0 {
            if sending {
                let more = rate.elapsed < Duration::from_millis(1250);
                io.write_u8(u8::from(more)).await?;
                io.flush().await?;
                if !more {
                    break;
                }
            } else {
                let more = io.read_u8().await?;
                ensure!(more <= 1, "Неверный ответ проверки.");
                if more == 0 {
                    break;
                }
            }
        }
        let start = Instant::now();
        if sending {
            for i in 0..bytes / BLOCK {
                io.write_all(&block).await?;
                if extended && i % 8 == 7 {
                    rate.sample(io);
                }
            }
            io.flush().await?;
            ensure!(
                io.read_u8().await? == !marker,
                "Нет подтверждения передачи."
            );
            rate.record(bytes, start.elapsed());
            if extended {
                rate.sample(io);
            }
        } else {
            for _ in 0..bytes / BLOCK {
                io.read_exact(&mut input).await?;
                ensure!(input == block, "Неверные данные проверки.");
            }
            rate.record(bytes, start.elapsed());
            io.write_u8(!marker).await?;
            io.flush().await?;
        }
    }
    Ok(rate)
}

fn estimate(up: f64, down: f64) -> usize {
    // Illustrative per-guest budget, not a game limit or a measured modpack requirement.
    (0.7 * (up / 5.).min(down / 1.)).floor() as usize
}

fn summary(samples: &mut [Duration], up: &Rate, down: &Rate, extended: bool) -> String {
    let jitter = samples
        .windows(2)
        .map(|w| w[0].abs_diff(w[1]).as_secs_f64() * 1000.)
        .sum::<f64>()
        / (samples.len() - 1) as f64;
    samples.sort_unstable();
    let median = samples[samples.len() / 2].as_secs_f64() * 1000.;
    let max = samples[samples.len() - 1].as_secs_f64() * 1000.;
    let mut text =
        format!("Пинг {median:.1} мс, максимум {max:.1} мс, колебания {jitter:.1} мс.\n");
    if extended {
        text.push_str(&format!(
            "Средняя / пик, Мбит/с · приём {:.1} / {:.1}, отдача {:.1} / {:.1}.\n",
            down.average(),
            down.peak,
            up.average(),
            up.peak
        ));
        if let Some(us) = up.loaded_us {
            text.push_str(&format!(
                "Макс. RTT TCP при отдаче {:.1} мс. ",
                us as f64 / 1000.
            ));
        }
        if let Some(bytes) = up.retries {
            text.push_str(&format!("Повторно TCP {bytes} Б.\n"));
        }
    } else {
        text.push_str(&format!(
            "Короткий тест · приём {:.1}, отдача {:.1} Мбит/с.\n",
            down.average(),
            up.average()
        ));
    }
    let guests = estimate(up.average(), down.average());
    if guests == 0 {
        text.push_str("По расчёту даже для одного гостя мало запаса. ");
    } else {
        text.push_str(&format!(
            "Если вы хост, по скорости канала хватит примерно на {} чел., включая вас. ",
            guests + 1
        ));
    }
    text.push_str("На гостя заложено 5 Мбит/с отдачи и 1 Мбит/с приёма, резерв 30%. Проверена одна пара, без учёта нагрузки мира.");
    if median > 100. || max > 200. || jitter > 30. || up.loaded_us.is_some_and(|u| u > 200_000) {
        text.push_str(
            "\nВысокая или нестабильная задержка. Возможны рывки даже при достаточной скорости.",
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loopback() -> Result<Adapter> {
        let bind: SocketAddr = "127.0.0.1:0".parse()?;
        Ok(Adapter {
            name: "Test".into(),
            id: "fixture".into(),
            ip: bind.ip(),
            index: interface(bind)?,
        })
    }

    #[tokio::test]
    async fn loopback_measures_both_directions_through_game_tls() -> Result<()> {
        let adapter = loopback()?;
        let (host, offer) = listen(&adapter, Instant::now() + LIMIT).await?;
        let (a, b) = tokio::try_join!(host.run(), connect(&adapter, &offer))?;
        for line in [a, b] {
            assert!(line.contains("Короткий тест") && line.contains("Пинг"));
            assert!(!line.contains("127.0.0.1") && !line.contains(&offer));
        }
        Ok(())
    }

    #[tokio::test]
    async fn extended_probe_reports_peaks_and_a_conditional_host_budget() -> Result<()> {
        let adapter = loopback()?;
        let (mut host, offer) = listen(&adapter, Instant::now() + LIMIT).await?;
        host.extended = true;
        let wire = format!("LMP2:{offer}");
        let (a, b) = tokio::try_join!(host.run(), connect(&adapter, &wire))?;
        for line in [a, b] {
            for label in ["Пинг", "колебания", "Средняя / пик", "резерв 30%"]
            {
                assert!(line.contains(label), "{line}");
            }
            assert!(!line.contains("127.0.0.1") && !line.contains(&offer));
        }
        Ok(())
    }

    #[test]
    fn host_budget_uses_both_directions_and_does_not_cap_groups_at_ten() {
        assert_eq!(estimate(186.5, 245.7), 26);
        assert_eq!(estimate(1., 200.), 0);
        assert_eq!(estimate(200., 10.), 7);
        let mut r = Rate::default();
        r.record(1_000_000, Duration::from_millis(100));
        r.record(1_000_000, Duration::from_millis(300));
        assert_eq!(r.average(), 40.);
        assert_eq!(r.peak, 80.);
        let msg = summary(
            &mut [
                Duration::from_millis(5),
                Duration::from_millis(300),
                Duration::from_millis(5),
            ],
            &r,
            &r,
            true,
        );
        assert!(msg.contains("6 чел.") && msg.contains("рывки"));
    }

    #[tokio::test]
    async fn game_stream_is_not_a_diagnostic_exchange() -> Result<()> {
        let adapter = loopback()?;
        let (host, offer) = listen(&adapter, Instant::now() + LIMIT).await?;
        let peer = Endpoint::guest(SocketAddr::new(adapter.ip, 0), &offer)?;
        let (result, sent) = tokio::join!(host.run(), async {
            let mut stream = peer.open().await?;
            stream.write_all(&[0; 4]).await?;
            stream.flush().await?;
            let mut header = [0; 4];
            stream.read_exact(&mut header).await?;
            Ok::<_, anyhow::Error>(header)
        });
        assert_eq!(&sent?, b"LMP1");
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Несовместимая версия")
        );
        Ok(())
    }

    #[tokio::test]
    async fn invalid_routes_and_forged_offer_fail_without_fallback() -> Result<()> {
        let adapter = loopback()?;
        let (host, mut offer) = listen(&adapter, Instant::now() + LIMIT).await?;
        let wrong = Adapter {
            index: 0,
            ..adapter.clone()
        };
        assert!(connect(&wrong, &offer).await.is_err());
        assert!(connect(&adapter, &"X".repeat(MAX_OFFER + 1)).await.is_err());
        let field = offer.rfind(',').unwrap() + 1;
        let changed = if offer.as_bytes()[field] == b'A' {
            "B"
        } else {
            "A"
        };
        offer.replace_range(field..field + 1, changed);
        let (a, b) = tokio::join!(host.run(), connect(&adapter, &offer));
        assert!(a.is_err() && b.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn expiration_and_cancellation_release_listener() -> Result<()> {
        for expire in [true, false] {
            let (host, offer) = listen(
                &loopback()?,
                Instant::now()
                    + if expire {
                        Duration::from_millis(25)
                    } else {
                        LIMIT
                    },
            )
            .await?;
            let addr = offer.split(',').nth(1).unwrap().parse::<SocketAddr>()?;
            if expire {
                assert_eq!(host.run().await.unwrap_err().to_string(), EXPIRED);
            } else {
                assert!(
                    tokio::time::timeout(Duration::from_millis(25), host.run())
                        .await
                        .is_err()
                );
            }
            let _listener = tokio::net::TcpListener::bind(addr).await?;
        }
        Ok(())
    }
}
