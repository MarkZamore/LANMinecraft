//! Optional, on-demand diagnostics. Only the selected VPN's local status
//! command runs, with fixed arguments. No peer is probed. Never persist or
//! log the CLI output (it can contain names and unrelated peer addresses).
use serde_json::Value;
use std::{
    fs::OpenOptions,
    io::Read,
    net::IpAddr,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr,
};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    NetworkManagement::IpHelper::{GetIpNetEntry2, MIB_IPNET_ROW2},
    Networking::WinSock::{
        AF_INET, AF_INET6, NlnsReachable, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_INET,
    },
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, GetDriveTypeW,
    },
    System::{
        Registry::{
            HKEY_LOCAL_MACHINE, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
        },
        Threading::{CREATE_NO_WINDOW, WaitForSingleObject},
    },
    UI::Shell::{CSIDL_COMMON_APPDATA, CSIDL_PROGRAM_FILES, CSIDL_WINDOWS, SHGetFolderPathW},
};

#[derive(Debug, PartialEq)]
enum Link {
    Direct,
    Relay,
    PeerRelay,
}

const UNKNOWN: &str = "Тип соединения внутри сети неизвестен.";

/// Blocking. Run on a worker only when the user requests diagnostics.
pub fn detect(adapter: &str, local: IpAddr, remote: IpAddr) -> &'static str {
    if local == remote || local.is_ipv4() != remote.is_ipv4() {
        return UNKNOWN;
    }
    let name = adapter.to_ascii_lowercase();
    if name.contains("radmin") {
        return "В Radmin VPN проверьте соединение с другом. Relay/TCP означает ретранслятор.";
    }
    if name.contains("hamachi") {
        return "В Hamachi зелёный значок означает прямую связь, синий — ретранслятор.";
    }
    let result = if name.contains("tailscale") {
        query(
            CSIDL_PROGRAM_FILES,
            r"Tailscale\tailscale.exe",
            &["status", "--json"],
        )
        .and_then(|bytes| tailscale(&bytes, local, remote))
    } else if name.contains("zerotier") {
        zerotier(adapter, local, remote)
    } else if name.contains("netbird") || name == "wt0" {
        query(
            CSIDL_PROGRAM_FILES,
            r"NetBird\netbird.exe",
            &["status", "--json"],
        )
        .and_then(|bytes| netbird(&bytes, local, remote))
    } else {
        None
    };
    match result {
        Some(Link::Direct) => "VPN сообщает о прямом соединении.",
        Some(Link::Relay) => "Соединение через ретранслятор VPN.",
        Some(Link::PeerRelay) => "Соединение через другой узел VPN.",
        None => UNKNOWN,
    }
}

fn folder(id: u32) -> Option<PathBuf> {
    let mut buf = [0; 260];
    // SHGetFolderPathW requires a writable MAX_PATH buffer. No CSIDL_FLAG_CREATE.
    if unsafe {
        SHGetFolderPathW(
            ptr::null_mut(),
            id as i32,
            ptr::null_mut(),
            0,
            buf.as_mut_ptr(),
        )
    } != 0
    {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0)?;
    // A redirected special folder must never turn the status command into
    // an executable on a UNC share or a mapped network drive.
    const DRIVE_FIXED: u32 = 3;
    if end < 3
        || buf[1] != b':' as u16
        || buf[2] != b'\\' as u16
        || unsafe { GetDriveTypeW([buf[0], buf[1], buf[2], 0].as_ptr()) } != DRIVE_FIXED
    {
        return None;
    }
    let path = PathBuf::from(String::from_utf16(&buf[..end]).ok()?);
    path.is_absolute().then_some(path)
}

// The official ZeroTier installer puts its CLI in ProgramData, not Program
// Files. Require that the system service is registered for this exact image.
// Treat ImagePath as comparison data only, never as an executable or command.
fn registered_zerotier(exe: &Path) -> Option<()> {
    let mut buf = [0u16; 1024];
    let mut size = size_of_val(&buf) as u32;
    // Fixed HKLM location, read-only. RegGetValueW null-terminates REG_SZ.
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows_sys::core::w!(r"SYSTEM\CurrentControlSet\Services\ZeroTierOneService"),
            windows_sys::core::w!("ImagePath"),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
            ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if result != 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0)?;
    let value = String::from_utf16(&buf[..end]).ok()?;
    let image = value
        .trim()
        .strip_prefix('"')
        .and_then(|s| s.split_once('"').map(|p| p.0))
        .unwrap_or(value.trim());
    image.eq_ignore_ascii_case(exe.to_str()?).then_some(())
}

fn query(base: u32, relative: &'static str, args: &[&'static str]) -> Option<Vec<u8>> {
    const LIMIT: u64 = 2 * 1024 * 1024;
    let root = folder(base)?;
    let exe = root.join(relative);
    if base == CSIDL_COMMON_APPDATA {
        registered_zerotier(&exe)?;
    }
    let _parents = lm_io::guard_existing_parents(&root, &exe).ok()?;
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&exe)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    let mut child = Command::new(&exe)
        .args(args)
        .current_dir(exe.parent()?)
        .env_clear()
        .env("SystemRoot", folder(CSIDL_WINDOWS)?)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    // Drain concurrently, so output larger than a Windows pipe cannot hang
    // the service query. Close the pipe on overflow and bound completion.
    let stdout = child.stdout.take()?;
    let reader = std::thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() <= LIMIT as usize).then_some(bytes)
    });
    // Child owns this handle until after wait(). Kill only our status client.
    if reader.is_err()
        || unsafe { WaitForSingleObject(child.as_raw_handle(), 2000) } != WAIT_OBJECT_0
    {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    if !child.wait().ok()?.success() {
        return None;
    }
    reader.ok()?.join().ok()?
}

fn only<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.next().is_none().then_some(first)
}

fn has_ip(list: &Value, ip: IpAddr) -> bool {
    list.as_array().is_some_and(|ips| {
        ips.iter()
            .any(|item| item.as_str().and_then(|v| v.parse().ok()) == Some(ip))
    })
}

// Mirror the CLI's active/direct/peer-relay/DERP distinction. The "Relay"
// field alone often names a home DERP server even for a direct connection.
fn tailscale(bytes: &[u8], local: IpAddr, remote: IpAddr) -> Option<Link> {
    let status: Value = serde_json::from_slice(bytes).ok()?;
    if !has_ip(&status["TailscaleIPs"], local) || status["BackendState"] != "Running" {
        return None;
    }
    let peer = only(
        status["Peer"]
            .as_object()?
            .values()
            .filter(|p| has_ip(&p["TailscaleIPs"], remote)),
    )?;
    if peer["Active"] != true || peer["Online"] != true {
        return None;
    }
    let populated = |key: &str| peer[key].as_str().is_some_and(|s| !s.is_empty());
    if populated("CurAddr") {
        Some(Link::Direct)
    } else if populated("PeerRelay") {
        Some(Link::PeerRelay)
    } else {
        populated("Relay").then_some(Link::Relay)
    }
}

fn assigned(address: &Value, ip: IpAddr) -> bool {
    address
        .as_str()
        .and_then(|s| s.split('/').next()?.parse().ok())
        == Some(ip)
}

fn netbird(bytes: &[u8], local: IpAddr, remote: IpAddr) -> Option<Link> {
    let status: Value = serde_json::from_slice(bytes).ok()?;
    let field = if local.is_ipv4() {
        "netbirdIp"
    } else {
        "netbirdIpv6"
    };
    if !assigned(&status[field], local) {
        return None;
    }
    let peer = only(
        status["peers"]["details"]
            .as_array()?
            .iter()
            .filter(|p| assigned(&p[field], remote)),
    )?;
    if peer["status"] != "Connected" {
        return None;
    }
    match peer["connectionType"].as_str()? {
        "P2P" => Some(Link::Direct),
        "Relayed" => Some(Link::Relay),
        _ => None,
    }
}

fn zerotier(adapter: &str, local: IpAddr, remote: IpAddr) -> Option<Link> {
    const CLI: &str = r"ZeroTier\One\zerotier-one_x64.exe";
    let nic = only(
        crate::net_adapters::list()
            .ok()?
            .into_iter()
            .filter(|a| a.name == adapter && a.ip == local),
    )?;
    let mac = neighbor(nic.index, remote)?;
    let networks = query(CSIDL_COMMON_APPDATA, CLI, &["-q", "-j", "listnetworks"])?;
    let id = zerotier_id(&networks, local, mac)?;
    let peers = query(CSIDL_COMMON_APPDATA, CLI, &["-q", "peers"])?;
    zerotier_link(&peers, &id)
}

// Read just the existing neighbor entry, without ARP requests or discovery.
fn neighbor(index: u32, remote: IpAddr) -> Option<[u8; 6]> {
    let address = match remote {
        IpAddr::V4(ip) => {
            let mut addr = SOCKADDR_IN {
                sin_family: AF_INET,
                ..Default::default()
            };
            addr.sin_addr.S_un.S_addr = u32::from_ne_bytes(ip.octets());
            SOCKADDR_INET { Ipv4: addr }
        }
        IpAddr::V6(ip) => {
            let mut addr = SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                ..Default::default()
            };
            addr.sin6_addr.u.Byte = ip.octets();
            SOCKADDR_INET { Ipv6: addr }
        }
    };
    let mut row = MIB_IPNET_ROW2 {
        Address: address,
        InterfaceIndex: index,
        ..Default::default()
    };
    // Both the address and interface index are initialized for this call.
    if unsafe { GetIpNetEntry2(&mut row) } != 0
        || row.State != NlnsReachable
        || row.PhysicalAddressLength != 6
    {
        return None;
    }
    row.PhysicalAddress[..6].try_into().ok()
}

// ZeroTier peers are keyed by node ID, not by the IP of the physical path.
// Match the virtual Ethernet address for this network (ZeroTierOne node/MAC.hpp).
fn zerotier_id(networks: &[u8], local: IpAddr, mac: [u8; 6]) -> Option<String> {
    let networks: Value = serde_json::from_slice(networks).ok()?;
    let network = only(networks.as_array()?.iter().filter(|n| {
        n["status"] == "OK"
            && n["assignedAddresses"]
                .as_array()
                .is_some_and(|ips| ips.iter().any(|ip| assigned(ip, local)))
    }))?;
    let id = network["nwid"].as_str()?;
    if id.len() != 16 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = u64::from_str_radix(id, 16).ok()?.to_le_bytes();
    let first = (bytes[0] & 0xfe) | 2;
    if mac[0] != if first == 0x52 { 0x32 } else { first } {
        return None;
    }
    let mut address = [0; 8];
    for i in 1..6 {
        address[i + 2] = mac[i] ^ bytes[i];
    }
    Some(format!("{:010x}", u64::from_be_bytes(address)))
}

fn zerotier_link(peers: &[u8], id: &str) -> Option<Link> {
    let text = std::str::from_utf8(peers).ok()?;
    let mut lines = text.lines();
    if lines.next()?.trim() != "200 peers" {
        return None;
    }
    let mut fields = only(
        lines
            .map(str::split_ascii_whitespace)
            .filter_map(|mut row| row.next()?.eq_ignore_ascii_case(id).then_some(row)),
    )?;
    fields.next()?; // version
    if fields.next()? != "LEAF" {
        return None;
    }
    fields.next()?; // latency
    match fields.next()? {
        "DIRECT" => Some(Link::Direct),
        "RELAY" => Some(Link::Relay),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const LOCAL: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(100, 64, 0, 1));
    const PEER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(100, 64, 0, 2));

    #[test]
    fn tailscale_requires_active_exact_peer_and_local_route() {
        let mut data = json!({
            "BackendState":"Running", "TailscaleIPs":[LOCAL],
            "Peer":{"a":{"TailscaleIPs":[PEER], "Active":true, "Online":true,
                "CurAddr":"192.0.2.5:52466","Relay":"fra"}}
        });
        let path = |data: &Value| tailscale(data.to_string().as_bytes(), LOCAL, PEER);
        assert_eq!(path(&data), Some(Link::Direct));
        data["Peer"]["a"]["CurAddr"] = json!("");
        assert_eq!(path(&data), Some(Link::Relay));
        data["Peer"]["a"]["PeerRelay"] = json!("100.64.0.5:4111:2");
        assert_eq!(path(&data), Some(Link::PeerRelay));
        data["Peer"]["b"] = data["Peer"]["a"].clone();
        assert_eq!(path(&data), None);
        data["Peer"]["b"] = Value::Null;
        data["Peer"]["a"]["Active"] = json!(false);
        assert_eq!(path(&data), None);
        data["Peer"]["a"]["Active"] = json!(true);
        data["TailscaleIPs"] = json!(["100.64.0.3"]);
        assert_eq!(path(&data), None);
    }

    #[test]
    fn netbird_rejects_stale_or_unrecognized_peer_states() {
        let mut data = json!({"netbirdIp":"100.64.0.1/16","peers":{"details":[
            {"netbirdIp":PEER,"status":"Connected","connectionType":"Relayed"}
        ]}});
        let path = |data: &Value| netbird(data.to_string().as_bytes(), LOCAL, PEER);
        assert_eq!(path(&data), Some(Link::Relay));
        data["peers"]["details"][0]["connectionType"] = json!("P2P");
        assert_eq!(path(&data), Some(Link::Direct));
        data["peers"]["details"][0]["status"] = json!("Disconnected");
        assert_eq!(path(&data), None);
        assert_eq!(netbird(b"{", LOCAL, PEER), None);
    }

    #[test]
    fn zerotier_matches_virtual_mac_and_node_not_the_underlay_ip() {
        let networks =
            br#"[{"nwid":"1234abcdeff09851","status":"OK","assignedAddresses":["100.64.0.1/24"]}]"#;
        let mac = [0x32, 0x99, 0xf2, 0xec, 0xc9, 0xae];
        let id = zerotier_id(networks, LOCAL, mac).unwrap();
        assert_eq!(id, "0102030405");
        assert!(zerotier_id(networks, PEER, mac).is_none());
        assert!(zerotier_id(networks, LOCAL, [0; 6]).is_none());
        let direct = b"200 peers\r\n<ztaddr> <ver> <role> <lat> <link>\r\n0102030405 1.16.2 LEAF 27 DIRECT 5 8 192.0.2.10/9993\r\n";
        assert_eq!(zerotier_link(direct, &id), Some(Link::Direct));
        assert_eq!(
            zerotier_link(b"200 peers\n0102030405 - LEAF -1 RELAY", &id),
            Some(Link::Relay)
        );
        assert_eq!(
            zerotier_link(b"200 peers\n0102030405 - PLANET 0 DIRECT", &id),
            None
        );
        assert_eq!(
            zerotier_link(b"200 peers\n0102030406 - LEAF 0 DIRECT", &id),
            None
        );
    }

    #[test]
    fn unsupported_providers_never_guess_a_tunnel_or_execute_a_custom_command() {
        assert_eq!(detect("unknown.exe", LOCAL, PEER), UNKNOWN);
        assert!(detect("Radmin VPN", LOCAL, PEER).contains("Relay/TCP"));
        assert!(detect("Hamachi", LOCAL, PEER).contains("зелёный"));
        assert_eq!(detect("Tailscale", LOCAL, LOCAL), UNKNOWN);
    }
}
