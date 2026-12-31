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
}

/// Call only after consent. Deliver the return string on the private peer
/// stream, never in diagnostics, and then immediately await Host::run.
pub(crate) async fn host(adapter: &Adapter) -> Result<(Host, String)> {
    let until = Instant::now() + LIMIT;
    timeout_at(until, async {
        check_adapter(adapter).await?;
        listen(adapter, until).await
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
            measure(channel, &self.adapter, true).await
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
    measure(channel, adapter, false).await
}

fn check_route(adapter: &Adapter, peer: SocketAddr) -> Result<()> {
    ensure!(
        peer.port() >= 1024 && interface(peer)? == adapter.index,
        "Нет маршрута к другу через выбранный адаптер."
    );
    Ok(())
}

fn interface(peer: SocketAddr) -> Result<u32> {
    let dest = match peer {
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
    };
    let mut index = 0;
    // SAFETY: the address and its family match, and both pointers remain
    // valid for this synchronous read of the Windows routing table.
    let status = unsafe { GetBestInterfaceEx(ptr::from_ref(&dest).cast(), &mut index) };
    ensure!(status == NO_ERROR && index != 0, "Нет маршрута к другу.");
    Ok(index)
}

async fn measure(mut io: Channel, adapter: &Adapter, host: bool) -> Result<String> {
    let tcp = io.get_ref().0;
    ensure!(tcp.local_addr()?.ip() == adapter.ip, "Сеть изменилась.");
    check_route(adapter, tcp.peer_addr()?)?;
    // Version the diagnostic exchange independently of the game stream.
    const PREFIX: &[u8; 4] = b"LMP1";
    io.write_all(PREFIX).await?;
    io.flush().await?;
    let mut header = [0; 4];
    io.read_exact(&mut header).await?;
    ensure!(&header == PREFIX, "Несовместимая версия проверки.");
    let mut samples = [Duration::ZERO; 5];
    let (mut upload, mut download) = (0., 0.);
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
        // Fixed payload and ACK. No remote size, duration or rate is trusted.
        // TCP/TLS is encrypted, so the VPN sees incompressible wire data.
        let block = vec![marker; BLOCK];
        let start = Instant::now();
        if sending {
            for _ in 0..BYTES / BLOCK {
                io.write_all(&block).await?;
            }
            io.flush().await?;
            ensure!(
                io.read_u8().await? == !marker,
                "Нет подтверждения передачи."
            );
            upload = mbps(start.elapsed());
        } else {
            let mut input = vec![0; BLOCK];
            for _ in 0..BYTES / BLOCK {
                io.read_exact(&mut input).await?;
                ensure!(input == block, "Неверные данные проверки.");
            }
            download = mbps(start.elapsed());
            io.write_u8(!marker).await?;
            io.flush().await?;
        }
    }
    samples.sort_unstable();
    let median = samples[2].as_secs_f64() * 1000.;
    Ok(format!(
        "Задержка {median:.1} мс. Приём {download:.1} Мбит/с, отправка {upload:.1} Мбит/с."
    ))
}

fn mbps(elapsed: Duration) -> f64 {
    BYTES as f64 * 8. / elapsed.as_secs_f64().max(1e-6) / 1_000_000.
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
            assert!(line.contains("Задержка") && line.matches("Мбит/с").count() == 2);
            assert!(!line.contains("127.0.0.1") && !line.contains(&offer));
        }
        Ok(())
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
