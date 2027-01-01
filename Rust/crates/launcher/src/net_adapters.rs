//! Local Windows interfaces only. The synchronous IP Helper calls belong on a worker.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    ffi::CStr,
    io,
    net::{IpAddr, SocketAddr},
    ptr,
};
use tokio::net::TcpSocket;
use windows_sys::Win32::{
    Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, NO_ERROR},
    NetworkManagement::{
        IpHelper::{
            GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
            GetAdaptersAddresses, IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
        },
        Ndis::IfOperStatusUp,
    },
    Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, IpDadStatePreferred, SOCKADDR_IN, SOCKADDR_IN6,
        SOCKET_ADDRESS,
    },
};

/// Windows can reuse the interface index. Match the permanent adapter ID before
/// using a newly enumerated index, display name or DHCP lease.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adapter {
    pub id: String,
    pub name: String,
    pub ip: IpAddr,
    pub index: u32,
}

impl Adapter {
    pub fn game_choice(&self, current: &[Self]) -> Self {
        if self.name.eq_ignore_ascii_case("Radmin VPN")
            && let Some(adapter) = current
                .iter()
                .filter(|a| a.id.eq_ignore_ascii_case(&self.id))
                .min_by_key(|a| a.ip)
        {
            return adapter.clone();
        }
        self.clone()
    }
    pub fn key(&self) -> String {
        format!("{}|{}", self.id, self.ip)
    }

    pub fn resolve(&self, current: &[Self]) -> Result<Self> {
        let same_interface =
            |a: &&Self| a.id.eq_ignore_ascii_case(&self.id) && a.ip.is_ipv4() == self.ip.is_ipv4();
        let mut choices = current.iter().filter(same_interface);
        // Prefer the exact selection even if Windows changed its enumeration order.
        if let Some(exact) = choices.clone().find(|a| a.ip == self.ip) {
            return Ok(exact.clone());
        }
        let first = choices
            .next()
            .context("Сеть отключена или недоступна. Проверьте выбранное подключение.")?;
        ensure!(
            choices.next().is_none(),
            "У адаптера несколько новых адресов. Выберите нужный адрес в настройках сети."
        );
        Ok(first.clone())
    }

    /// Checks this machine's TCP binding only. No listener or remote probe.
    pub fn check(&self) -> Result<()> {
        self.validate(&list()?)?;
        let socket = if self.ip.is_ipv4() {
            TcpSocket::new_v4()
        } else {
            TcpSocket::new_v6()
        }?;
        socket
            .bind(SocketAddr::new(self.ip, 0))
            .context("Не удалось использовать адрес выбранной сети")
    }

    fn validate(&self, current: &[Self]) -> Result<()> {
        let live = self.resolve(current)?;
        ensure!(
            live.ip == self.ip && live.index == self.index,
            "Подключение изменилось. Обновите список сетей."
        );
        ensure!(
            !current
                .iter()
                .any(|a| a.ip == self.ip && a.index != self.index),
            "Этот адрес используется несколькими сетями. Проверьте настройки сетевых адаптеров."
        );
        Ok(())
    }
}

pub(crate) fn usable(ip: IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    match ip {
        // Some VPNs use addresses outside of RFC 1918.
        IpAddr::V4(v4) => (1..224).contains(&v4.octets()[0]) && !v4.is_link_local(),
        IpAddr::V6(v6) => {
            v6.segments()[..2] != [0x2001, 0]
                && !v6.is_unicast_link_local()
                && v6.to_ipv4_mapped().is_none()
        }
    }
}

fn hidden(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("vethernet (wsl") || n.contains("teredo")
}

pub fn list() -> Result<Vec<Adapter>> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut bytes = 15 * 1024u32;
    for _ in 0..3 {
        ensure!(
            (1..=16 * 1024 * 1024).contains(&bytes),
            "Неверный размер списка сетевых подключений"
        );
        // Allocate in whole structures for the required alignment. IP Helper
        // writes both the linked records and their referenced strings here.
        let count = (bytes as usize).div_ceil(size_of::<IP_ADAPTER_ADDRESSES_LH>());
        let mut buffer = vec![IP_ADAPTER_ADDRESSES_LH::default(); count];
        let head = buffer.as_mut_ptr();
        // SAFETY: head is aligned and writable for at least bytes, and no
        // interior pointers survive the call to collect below.
        let status =
            unsafe { GetAdaptersAddresses(AF_UNSPEC.into(), flags, ptr::null(), head, &mut bytes) };
        match status {
            ERROR_BUFFER_OVERFLOW => continue,
            ERROR_NO_DATA => return Ok(Vec::new()),
            NO_ERROR => {
                // SAFETY: GetAdaptersAddresses succeeded and buffer is still alive.
                return Ok(unsafe { collect(head) });
            }
            code => {
                return Err(io::Error::from_raw_os_error(code as i32))
                    .context("Не удалось получить список сетевых подключений");
            }
        }
    }
    bail!("Список сетевых подключений изменился. Обновите его ещё раз.")
}

unsafe fn collect(mut head: *const IP_ADAPTER_ADDRESSES_LH) -> Vec<Adapter> {
    let mut result = Vec::new();
    // SAFETY: all records and NUL-terminated strings belong to the successful
    // Windows snapshot held by the caller. Copy out owned data only.
    unsafe {
        while let Some(nic) = head.as_ref() {
            head = nic.Next;
            if nic.OperStatus != IfOperStatusUp
                || nic.IfType == IF_TYPE_SOFTWARE_LOOPBACK
                || nic.AdapterName.is_null()
            {
                continue;
            }
            let Ok(id) = CStr::from_ptr(nic.AdapterName.cast()).to_str() else {
                continue;
            };
            if id.is_empty() {
                continue;
            }
            let mut name = wide(nic.FriendlyName);
            if name.is_empty() {
                name = wide(nic.Description);
            }
            if name.is_empty() {
                name = "Локальная сеть".into();
            }
            if hidden(&name) || hidden(&wide(nic.Description)) {
                continue;
            }
            let mut next = nic.FirstUnicastAddress;
            while let Some(address) = next.as_ref() {
                next = address.Next;
                if address.DadState != IpDadStatePreferred {
                    continue;
                }
                let Some(ip) = socket_ip(address.Address).filter(|ip| usable(*ip)) else {
                    continue;
                };
                let index = if ip.is_ipv4() {
                    nic.Anonymous1.Anonymous.IfIndex
                } else {
                    nic.Ipv6IfIndex
                };
                if index > 0 {
                    result.push(Adapter {
                        id: id.into(),
                        name: name.clone(),
                        ip,
                        index,
                    });
                }
            }
        }
    }
    result.sort_unstable_by(|a, b| (&a.name, a.ip, &a.id).cmp(&(&b.name, b.ip, &b.id)));
    result.dedup_by(|a, b| a.id == b.id && a.ip == b.ip);
    result
}

unsafe fn wide(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: Windows provides each non-null name as a terminated UTF-16 string.
    let mut len = 0;
    unsafe {
        while *text.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
            .trim()
            .chars()
            .filter(|ch| !ch.is_control())
            .take(128)
            .collect()
    }
}

unsafe fn socket_ip(address: SOCKET_ADDRESS) -> Option<IpAddr> {
    let len = usize::try_from(address.iSockaddrLength).ok()?;
    if address.lpSockaddr.is_null() || len < size_of::<u16>() {
        return None;
    }
    // SAFETY: the API supplies a valid address buffer. Verify the family and
    // length before reading each concrete record in network byte order.
    unsafe {
        let addr = address.lpSockaddr;
        match addr.cast::<u16>().read_unaligned() {
            AF_INET if len >= size_of::<SOCKADDR_IN>() => {
                let v4 = addr.cast::<SOCKADDR_IN>().read_unaligned();
                Some(v4.sin_addr.S_un.S_addr.to_ne_bytes().into())
            }
            AF_INET6 if len >= size_of::<SOCKADDR_IN6>() => {
                let v6 = addr.cast::<SOCKADDR_IN6>().read_unaligned();
                Some(v6.sin6_addr.u.Byte.into())
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(id: &str, ip: &str, index: u32) -> Adapter {
        Adapter {
            id: id.into(),
            name: "Сеть".into(),
            ip: ip.parse().unwrap(),
            index,
        }
    }

    #[test]
    fn windows_address_bytes_are_network_order_and_short_addresses_are_rejected() {
        let mut v4 = SOCKADDR_IN {
            sin_family: AF_INET,
            ..Default::default()
        };
        v4.sin_addr.S_un.S_addr = u32::from_ne_bytes([26, 1, 2, 3]);
        let mut v6 = SOCKADDR_IN6 {
            sin6_family: AF_INET6,
            ..Default::default()
        };
        v6.sin6_addr.u.Byte = [0xfd, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 42];
        for (ptr, size, expected) in [
            (
                ptr::from_mut(&mut v4).cast(),
                size_of::<SOCKADDR_IN>(),
                "26.1.2.3",
            ),
            (
                ptr::from_mut(&mut v6).cast(),
                size_of::<SOCKADDR_IN6>(),
                "fd01::2a",
            ),
        ] {
            let mut address = SOCKET_ADDRESS {
                lpSockaddr: ptr,
                iSockaddrLength: size as i32,
            };
            // SAFETY: both stack records remain live throughout the loop.
            unsafe {
                assert_eq!(socket_ip(address), Some(expected.parse().unwrap()));
                address.iSockaddrLength -= 1;
                assert!(socket_ip(address).is_none());
            }
        }
    }

    #[test]
    fn vpn_ranges_are_unrestricted_but_nonroutable_entries_are_hidden() {
        assert!(hidden("vEthernet (WSL (Hyper-V firewall))"));
        assert!(hidden("Teredo Tunneling Pseudo-Interface"));
        assert!(!hidden("vEthernet (Local)"));
        assert!(!usable("2001:0:1::1".parse().unwrap()));
        for ip in ["25.1.2.3", "26.1.2.3", "100.64.0.3", "10.0.0.1", "fd00::1"] {
            assert!(usable(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "0.0.0.0",
            "127.0.0.2",
            "169.254.1.3",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fe80::1",
            "ff02::1",
            "::ffff:10.2.3.4",
        ] {
            assert!(!usable(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn saved_selection_is_bound_to_adapter_and_family_across_dhcp_and_renames() {
        let old = adapter("vpn", "26.5.6.7", 2);
        let saved: Adapter = serde_json::from_value(serde_json::to_value(&old).unwrap()).unwrap();
        let mut now = adapter("VPN", "26.5.6.8", 6);
        now.name = "Новое имя".into();
        let unavailable = [
            adapter("other", "26.5.6.7", 2),
            adapter("vpn", "fd00::8", 6),
        ];
        assert!(saved.resolve(&unavailable).is_err());
        assert_eq!(saved.resolve(std::slice::from_ref(&now)).unwrap(), now);
        assert!(saved.validate(std::slice::from_ref(&now)).is_err());
        let another = adapter("vpn", "26.5.6.9", 6);
        assert!(saved.resolve(&[now.clone(), another.clone()]).is_err());
        assert_ne!(another.key(), now.key());
        assert_eq!(saved.resolve(&[now, another, old.clone()]).unwrap(), old);
        assert!(
            old.validate(&[old.clone(), adapter("other", "26.5.6.7", 4)])
                .is_err()
        );
    }

    #[test]
    fn windows_snapshot_contains_only_stable_selectable_entries() {
        let adapters = list().unwrap();
        for a in &adapters {
            assert!(usable(a.ip) && !a.id.is_empty() && !a.name.is_empty() && a.index != 0);
            assert_eq!(a.resolve(&adapters).unwrap(), *a);
        }
    }
}
