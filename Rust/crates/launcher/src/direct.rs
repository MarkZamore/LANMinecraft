//! One private child per authorized e4steam bridge. The invitation (including
//! key material) travels only through the original authenticated Steam stream.
//! No game listener or file is exposed by this process.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ring::rand::{SecureRandom, SystemRandom};
use std::{
    ffi::OsStr,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{self, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpSocket},
    time::{sleep, timeout},
};
use tokio_rustls::{
    TlsAcceptor, TlsConnector, TlsStream,
    rustls::{
        ClientConfig, RootCertStore, ServerConfig,
        pki_types::{CertificateDer, PrivatePkcs8KeyDer},
        version::TLS13,
    },
};

// Reuse the workspace TLS backend for ephemeral, pinned game sessions.
#[allow(deprecated, reason = "MSVC static ring backend, TLS 1.3 only")]
fn default_provider() -> tokio_rustls::rustls::crypto::CryptoProvider {
    tokio_rustls::rustls::crypto::ring::default_provider()
}
mod stream;
pub(crate) use stream::tcp_info;
const DOMAIN: &str = "lanminecraft.invalid";
const HELLO: &[u8; 4] = b"LMD1";
pub(crate) type Channel = TlsStream<tokio::net::TcpStream>;

#[derive(Copy, Clone)]
pub enum Role {
    Host,
    Guest,
}

pub fn role(arg: Option<&OsStr>) -> Option<Role> {
    match arg?.to_str()? {
        "--lan-host" => Some(Role::Host),
        "--lan-guest" => Some(Role::Guest),
        _ => None,
    }
}
pub fn run(role: Role) -> i32 {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 1;
    };
    let result = rt.block_on(session(role));
    // A blocked stdin read belongs to this short-lived child, never the UI.
    rt.shutdown_background();
    if result.is_ok() { 0 } else { 1 }
}

pub(crate) enum Endpoint {
    Host {
        listener: TcpListener,
        tls: TlsAcceptor,
        secret: [u8; 32],
    },
    Guest {
        local: SocketAddr,
        peer: SocketAddr,
        tls: TlsConnector,
        secret: [u8; 32],
    },
}

fn local_addr(text: &str) -> Result<SocketAddr> {
    let bind = if text.contains(':') {
        format!("[{text}]:0").parse::<SocketAddr>()?
    } else {
        SocketAddr::new(text.parse::<IpAddr>()?, 0)
    };
    valid_addr(bind)?;
    Ok(bind)
}

fn valid_addr(a: SocketAddr) -> Result<()> {
    let ip = a.ip().to_canonical();
    ensure!(
        ip == a.ip()
            && !ip.is_unspecified()
            && !ip.is_multicast()
            && ip != std::net::Ipv4Addr::BROADCAST,
        "invalid unicast address"
    );
    Ok(())
}
impl Endpoint {
    pub(crate) async fn host(local: SocketAddr) -> Result<(Self, String)> {
        let listener = TcpListener::bind(local).await?;
        let cert = rcgen::generate_simple_self_signed(vec![DOMAIN.into()])?;
        let mut secret = [0; 32];
        SystemRandom::new()
            .fill(&mut secret)
            .map_err(|_| anyhow::anyhow!("entropy"))?;
        let der = cert.cert.der().clone();
        let offer = format!(
            "v1,{},{},{}",
            listener.local_addr()?,
            B64.encode(&der),
            B64.encode(secret)
        );
        let server = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_protocol_versions(&[&TLS13])?
            .with_no_client_auth()
            .with_single_cert(
                vec![der],
                PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()).into(),
            )?;
        Ok((
            Self::Host {
                listener,
                tls: TlsAcceptor::from(Arc::new(server)),
                secret,
            },
            offer,
        ))
    }
    pub(crate) fn guest(local: SocketAddr, offer: &str) -> Result<Self> {
        let mut parts = offer.split(',');
        ensure!(parts.next() == Some("v1"), "version");
        let mut peer = parts.next().context("peer")?.parse::<SocketAddr>()?;
        valid_addr(peer)?;
        ensure!(
            peer.port() > 0
                && local.is_ipv4() == peer.is_ipv4()
                && local.ip().is_loopback() == peer.ip().is_loopback(),
            "incompatible interface"
        );
        if let (SocketAddr::V6(a), SocketAddr::V6(b)) = (local, &mut peer) {
            b.set_scope_id(if b.ip().is_unicast_link_local() {
                a.scope_id()
            } else {
                0
            });
        }
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(
            B64.decode(parts.next().context("pin")?)?,
        ))?;
        let secret = B64
            .decode(parts.next().context("proof")?)?
            .try_into()
            .ok()
            .context("proof length")?;
        ensure!(parts.next().is_none(), "trailing data");
        let client = ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_protocol_versions(&[&TLS13])?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self::Guest {
            local,
            peer,
            tls: TlsConnector::from(Arc::new(client)),
            secret,
        })
    }
    pub(crate) async fn open(&self) -> Result<Channel> {
        match self {
            Self::Host {
                listener,
                tls,
                secret,
            } => {
                let (tcp, _) = listener.accept().await?;
                tcp.set_nodelay(true)?;
                let mut stream = tls.accept(tcp).await?;
                let mut proof = [0; 32];
                stream.read_exact(&mut proof).await?;
                ensure!(bool::from(secret.ct_eq(&proof)), "denied");
                stream.write_all(HELLO).await?;
                stream.flush().await?;
                Ok(stream.into())
            }
            Self::Guest {
                local,
                peer,
                tls,
                secret,
            } => {
                let socket = if local.is_ipv4() {
                    TcpSocket::new_v4()?
                } else {
                    TcpSocket::new_v6()?
                };
                socket.bind(*local)?;
                let tcp = socket.connect(*peer).await?;
                tcp.set_nodelay(true)?;
                let mut stream = tls.connect(DOMAIN.try_into()?, tcp).await?;
                stream.write_all(secret).await?;
                stream.flush().await?;
                let mut ok = [0; 4];
                stream.read_exact(&mut ok).await?;
                ensure!(&ok == HELLO, "denied");
                Ok(stream.into())
            }
        }
    }
    async fn connect(&self) -> Result<Channel> {
        loop {
            if let Ok(Ok(channel)) = timeout(Duration::from_secs(3), self.open()).await {
                return Ok(channel);
            }
            sleep(Duration::from_millis(150)).await;
        }
    }
}
async fn session(role: Role) -> Result<()> {
    let mut stdin = BufReader::new(io::stdin());
    let mut stdout = io::stdout();
    let mut line = String::new();
    (&mut stdin).take(4096).read_line(&mut line).await?;
    ensure!(line.ends_with('\n') && line.is_ascii(), "header");
    let line = line.trim_end();
    let endpoint = match role {
        Role::Host => {
            let (host, offer) = Endpoint::host(local_addr(line)?).await?;
            stdout.write_all(format!("{offer}\n").as_bytes()).await?;
            stdout.flush().await?;
            host
        }
        Role::Guest => {
            let Some((local, offer)) = line.split_once(' ') else {
                bail!("offer")
            };
            Endpoint::guest(local_addr(local)?, offer)?
        }
    };
    let started = std::time::Instant::now();
    let mut channel = timeout(Duration::from_secs(20), endpoint.connect()).await??;
    eprintln!(
        "[LANMinecraft] LAN TLS connected in {} ms",
        started.elapsed().as_millis()
    );
    stdout.write_all(b"OK\n").await?;
    stdout.flush().await?;
    let mut state = stream::Session::start();
    loop {
        if state.pump(channel, &mut stdin, &mut stdout).await? {
            eprintln!(
                "[LANMinecraft] LAN closed, received {} B, confirmed {} B",
                state.received, state.base
            );
            return Ok(());
        }
        let interrupted = std::time::Instant::now();
        eprintln!(
            "[LANMinecraft] LAN interrupted, received {} B, confirmed {} B",
            state.received, state.base
        );
        channel = timeout(Duration::from_secs(10), endpoint.connect()).await??;
        state.reconnected();
        eprintln!(
            "[LANMinecraft] LAN reconnected in {} ms",
            interrupted.elapsed().as_millis()
        );
    }
}
// Session-local presence hint only. The scoped, expiring request file remains
// authoritative. No handles, disk probes or timers retained by an idle bridge.
#[cfg(feature = "desktop")]
pub(crate) fn monitoring(publish: bool) -> Option<std::os::windows::io::OwnedHandle> {
    use std::{
        os::windows::io::{FromRawHandle, OwnedHandle},
        ptr,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, EVENT_MODIFY_STATE, OpenEventW};
    let name = windows_sys::core::w!("Local\\LANMinecraft.NetworkDiagnostics.569");
    // SAFETY: the static name is nul terminated. Both APIs return an owned
    // kernel handle on success, immediately wrapped for automatic close.
    let raw = unsafe {
        if publish {
            CreateEventW(ptr::null(), 1, 0, name)
        } else {
            OpenEventW(EVENT_MODIFY_STATE, 0, name)
        }
    };
    if raw.is_null() {
        return None;
    }
    Some(unsafe { OwnedHandle::from_raw_handle(raw) })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_endpoint_selection() {
        for bad in [
            "0.0.0.0",
            "::",
            "ff12::1",
            "255.255.255.255",
            "::ffff:127.0.0.1",
            "localhost",
            "192.168.0.1:8080",
        ] {
            assert!(local_addr(bad).is_err());
        }
        assert_eq!(
            local_addr("fe80::a%16").unwrap().to_string(),
            "[fe80::a%16]:0"
        );
        assert!(role(Some(OsStr::new("--lan-host-extra"))).is_none());
    }
    #[tokio::test]
    async fn offer_cannot_redirect_across_address_families_or_into_loopback() {
        let (_, offer) = Endpoint::host(local_addr("127.0.0.1").unwrap())
            .await
            .unwrap();
        for addr in ["::1", "10.0.0.1"] {
            assert!(Endpoint::guest(local_addr(addr).unwrap(), &offer).is_err());
        }
        assert!(Endpoint::guest(local_addr("127.0.0.1").unwrap(), &format!("{offer},")).is_err());
    }
}
