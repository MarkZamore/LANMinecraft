//! Rich presence and direct greetings use the same set of launcher-owned keys.
use crate::{
    Incoming, PeerNetwork, SteamClient, SteamId,
    protocol::{self, PROTOCOL_VERSION, compatible, invalid},
};
use serde::{Deserialize, Serialize, ser::SerializeMap};
use std::{
    collections::{BTreeMap, HashMap},
    io,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Presence {
    pub protocol_version: u32,
    pub player_name: String,
    pub minecraft_uuid: String,
    pub pack_hash: String,
    pub pack_name: String,
    pub release: u32,
    pub state: String,
    pub skin_sha256: String,
    pub skin_model: String,
    pub world_id: String,
    /// Encoded "version;provider:modVersion:worldContext;..." announcement.
    pub waypoints: String,
    pub diagnostic_version: u32,
}
impl Default for Presence {
    fn default() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            player_name: String::new(),
            minecraft_uuid: String::new(),
            pack_hash: String::new(),
            pack_name: String::new(),
            release: 0,
            state: "idle".into(),
            skin_sha256: String::new(),
            skin_model: "classic".into(),
            world_id: String::new(),
            waypoints: String::new(),
            diagnostic_version: PROTOCOL_VERSION,
        }
    }
}

fn clamp(s: &str) -> String {
    let s = s.trim();
    if s.len() <= 256 {
        return s.to_owned();
    }
    let mut n = 0;
    s.chars()
        .take_while(|c| {
            n += c.len_utf16();
            n <= 256
        })
        .collect()
}

impl Presence {
    pub fn keys(&self) -> [(&'static str, String); 12] {
        let skin = if self.skin_sha256.is_empty() {
            String::new()
        } else {
            format!("{}|{}", self.skin_sha256, self.skin_model)
        };
        let mut wp = String::new();
        for field in self.waypoints.split(';') {
            let sep = if wp.is_empty() { "" } else { ";" };
            if wp.encode_utf16().count() + sep.len() + field.encode_utf16().count() > 256 {
                break;
            }
            wp.push_str(sep);
            wp.push_str(field);
        }
        [
            ("lanmc", "1".into()),
            ("lanmc_v", PROTOCOL_VERSION.to_string()),
            ("lanmc_name", clamp(&self.player_name)),
            ("lanmc_uuid", clamp(&self.minecraft_uuid)),
            ("lanmc_pack", clamp(&self.pack_hash)),
            ("lanmc_state", clamp(&self.state)),
            ("lanmc_skin", clamp(&skin)),
            ("lanmc_world", clamp(&self.world_id)),
            ("lanmc_wp", wp),
            ("lanmc_diag", self.diagnostic_version.to_string()),
            ("lanmc_build", clamp(&self.pack_name)),
            ("lanmc_rel", self.release.to_string()),
        ]
    }

    pub fn decode(read: impl Fn(&str) -> String) -> Option<Self> {
        if read("lanmc") != "1" {
            return None;
        }
        let number = |key: &str| {
            let v = read(key);
            if v.bytes().all(|b| b.is_ascii_digit()) {
                v.parse().unwrap_or(0)
            } else {
                0
            }
        };
        let mut p = Self {
            protocol_version: number("lanmc_v"),
            player_name: clamp(&read("lanmc_name")),
            release: number("lanmc_rel"),
            diagnostic_version: 0,
            ..Self::default()
        };
        if !compatible(p.protocol_version) {
            return Some(p);
        }
        p.minecraft_uuid = read("lanmc_uuid");
        p.pack_hash = read("lanmc_pack");
        p.pack_name = read("lanmc_build");
        p.world_id = read("lanmc_world");
        p.waypoints = read("lanmc_wp");
        p.diagnostic_version = number("lanmc_diag");
        p.state = match read("lanmc_state").as_str() {
            s @ ("ingame" | "hosting" | "preparing" | "offline") => s.to_owned(),
            _ => "idle".into(),
        };
        if let Some((sha, model)) = read("lanmc_skin").split_once('|')
            && sha.len() == 64
            && sha.bytes().all(|c| c.is_ascii_hexdigit())
        {
            p.skin_sha256 = sha.to_uppercase();
            if model == "slim" {
                p.skin_model = "slim".into();
            }
        }
        Some(p)
    }
}
impl Serialize for Presence {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(12))?;
        for (k, v) in self.keys() {
            m.serialize_entry(k, &v)?;
        }
        m.end()
    }
}
impl SteamClient {
    pub fn publish_presence(&self, p: &Presence) -> Result<(), String> {
        let refused = p
            .keys()
            .into_iter()
            .filter(|(k, v)| !self.set_key(k, v))
            .count();
        if refused > 0 {
            return Err(format!("Steam не принял {refused} полей статуса"));
        }
        Ok(())
    }
    pub fn publish_departure(&self, p: &Presence) -> Result<(), String> {
        self.publish_presence(&Presence {
            state: "offline".into(),
            skin_sha256: String::new(),
            world_id: String::new(),
            waypoints: String::new(),
            ..p.clone()
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    pub id: SteamId,
    pub persona: String,
    pub presence: Presence,
    pub outside: bool,
}
impl Peer {
    pub fn supports_diagnostic_logs(&self) -> bool {
        self.compatible()
            && (self.presence.protocol_version == 0 || compatible(self.presence.diagnostic_version))
    }
    pub fn compatible(&self) -> bool {
        !self.outside
            && (self.presence.protocol_version == 0 || compatible(self.presence.protocol_version))
    }
    pub fn name(&self) -> String {
        let player = self.presence.player_name.trim();
        let persona = self.persona.trim();
        if player.is_empty() {
            return if persona.is_empty() {
                "Неизвестный игрок".into()
            } else {
                persona.into()
            };
        }
        if persona.is_empty() || player.to_uppercase() == persona.to_uppercase() {
            return player.into();
        }
        format!("{player} ({persona})")
    }
    pub fn in_game(&self) -> bool {
        matches!(self.presence.state.as_str(), "ingame" | "hosting")
    }
    pub fn status(&self) -> String {
        self.status_for(&self.presence.pack_name)
    }
    /// Show the locally verified title without changing the identifier on
    /// the wire. Unknown and incompatible versions have their own labels.
    pub fn status_for(&self, display_pack: &str) -> String {
        let p = &self.presence;
        let display_pack = display_pack.trim();
        let label = if self.outside {
            if display_pack.is_empty() {
                "В другой игре"
            } else {
                display_pack
            }
        } else if p.protocol_version == 0 {
            return "на связи, данные Steam недоступны".into();
        } else if !self.compatible() {
            "нужно обновить лаунчер"
        } else if self.in_game() && !display_pack.is_empty() {
            display_pack
        } else if p.release > 0 {
            return format!("В лаунчере {}", p.release);
        } else {
            return "В лаунчере".into();
        };
        if p.release > 0 {
            format!("{label} на {}", p.release)
        } else {
            label.to_owned()
        }
    }
}

#[derive(Default)]
pub struct PeerDirectory {
    peers: BTreeMap<SteamId, (Peer, Instant)>,
    requests: HashMap<SteamId, (Instant, Instant)>,
    last: HashMap<SteamId, (String, u32)>,
    greeted: HashMap<SteamId, Instant>,
    direct_skins: HashMap<SteamId, (Instant, crate::SkinInfo)>,
}
impl PeerDirectory {
    pub fn introduce(&mut self, peer: Peer) {
        let now = Instant::now();
        let p = &peer.presence;
        if p.minecraft_uuid
            .eq_ignore_ascii_case(&crate::minecraft_uuid(peer.id))
        {
            if p.skin_sha256.is_empty() {
                self.direct_skins.remove(&peer.id);
            } else {
                self.direct_skins.insert(
                    peer.id,
                    (
                        now,
                        crate::SkinInfo {
                            sha256: p.skin_sha256.clone(),
                            model: p.skin_model.clone(),
                        },
                    ),
                );
            }
        }
        self.peers.insert(peer.id, (peer, now));
    }

    fn observe(
        &mut self,
        now: Instant,
        id: SteamId,
        persona: String,
        shared: bool,
        first: Instant,
        value: Option<Presence>,
    ) {
        if let Some(p) = &value
            && (p.release > 0 || !p.pack_name.is_empty())
        {
            self.last.insert(id, (p.pack_name.clone(), p.release));
        }
        let leaving = value.as_ref().is_some_and(|p| p.state == "offline");
        let previous = self.peers.get(&id);
        if leaving {
            self.direct_skins.remove(&id);
        }
        let outside = if leaving {
            if !shared {
                self.peers.remove(&id);
                self.greeted.remove(&id);
                return;
            }
            true
        } else {
            value.is_none()
                && shared
                && now.saturating_duration_since(first) >= Duration::from_secs(10)
                && previous.is_none_or(|(p, _)| p.outside)
        };
        let presence = if outside {
            let (pack_name, release) = self.last.get(&id).cloned().unwrap_or_default();
            Presence {
                pack_name,
                release,
                protocol_version: 0,
                diagnostic_version: 0,
                ..Presence::default()
            }
        } else if let Some(mut v) = value {
            // Steam can deliver the host's state before its optional skin key.
            // Keep only the matching friend's direct Hello until the next
            // greeting interval, or until Steam supplies a complete value.
            if !v.skin_sha256.is_empty() {
                self.direct_skins.remove(&id);
            } else if let Some((at, skin)) = self.direct_skins.get(&id)
                && now.saturating_duration_since(*at) < Duration::from_secs(130)
                && v.minecraft_uuid
                    .eq_ignore_ascii_case(&crate::minecraft_uuid(id))
            {
                v.skin_sha256.clone_from(&skin.sha256);
                v.skin_model.clone_from(&skin.model);
            }
            v
        } else {
            return;
        };
        self.peers.insert(
            id,
            (
                Peer {
                    id,
                    persona,
                    presence,
                    outside,
                },
                now,
            ),
        );
    }

    pub fn refresh(&mut self, client: &SteamClient) -> Vec<Peer> {
        let now = Instant::now();
        if client.ready() {
            let friends = client.friends();
            for f in &friends {
                if f.id == client.account().id {
                    continue;
                }
                let first = match self.requests.get_mut(&f.id) {
                    Some((first, last)) => {
                        if now.duration_since(*last) >= Duration::from_secs(30) {
                            client.request_presence(f.id);
                            *last = now;
                        }
                        *first
                    }
                    None => {
                        client.request_presence(f.id);
                        self.requests.insert(f.id, (now, now));
                        now
                    }
                };
                let p = Presence::decode(|key| client.read_key(f.id, key));
                self.observe(now, f.id, f.persona.clone(), f.in_shared_app, first, p);
            }
            for id in client.connected_peers() {
                self.peers
                    .entry(id)
                    .or_insert_with(|| {
                        let persona = friends
                            .iter()
                            .find(|f| f.id == id)
                            .map_or_else(|| id.to_string(), |f| f.persona.clone());
                        (
                            Peer {
                                id,
                                persona: persona.clone(),
                                presence: Presence {
                                    protocol_version: 0,
                                    diagnostic_version: 0,
                                    player_name: persona,
                                    ..Presence::default()
                                },
                                outside: false,
                            },
                            now,
                        )
                    })
                    .1 = now;
            }
        }
        self.peers.retain(|_, (_, seen)| {
            now.saturating_duration_since(*seen) <= Duration::from_secs(180)
        });
        self.direct_skins
            .retain(|id, _| self.peers.contains_key(id));
        self.greeted.retain(|id, _| self.peers.contains_key(id));
        let mut peers = self
            .peers
            .values()
            .map(|(p, _)| p.clone())
            .collect::<Vec<_>>();
        peers.sort_by_cached_key(|p| p.name().to_lowercase());
        peers
    }

    /// Returns each due peer once. Greet from a bounded worker, never here.
    pub fn due_greetings(&mut self) -> Vec<SteamId> {
        let now = Instant::now();
        let mut result = Vec::new();
        for (&id, (p, _)) in &self.peers {
            if p.outside
                || p.presence.protocol_version == 0
                || self
                    .greeted
                    .get(&id)
                    .is_some_and(|seen| now.duration_since(*seen) < Duration::from_secs(120))
            {
                continue;
            }
            self.greeted.insert(id, now);
            result.push(id);
        }
        result
    }
    pub fn forget_greeting(&mut self, id: SteamId) {
        self.greeted.remove(&id);
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Hello<'a> {
    protocol: &'static str,
    protocol_version: u32,
    presence: Option<&'a Presence>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Introduction {
    protocol: String,
    protocol_version: u32,
    presence: Option<BTreeMap<String, String>>,
}

pub fn greet(network: &PeerNetwork, peer: SteamId, local: &Presence) -> io::Result<()> {
    let timeout = Duration::from_secs(15);
    let mut s = network.connect_timeout(peer, timeout)?;
    s.set_read_timeout(timeout);
    s.set_write_timeout(timeout);
    protocol::write_json(
        &mut s,
        &Hello {
            protocol: protocol::HELLO,
            protocol_version: PROTOCOL_VERSION,
            presence: Some(local),
        },
    )?;
    let ack: Introduction = protocol::read_json(&mut s)?;
    if ack.protocol != protocol::HELLO || !compatible(ack.protocol_version) {
        return Err(invalid("Неверное подтверждение приветствия"));
    }
    Ok(())
}

pub fn receive_greeting(incoming: &mut Incoming) -> io::Result<Peer> {
    let hello: Introduction = serde_json::from_slice(&incoming.first).map_err(invalid)?;
    if hello.protocol != protocol::HELLO || !compatible(hello.protocol_version) {
        return Err(invalid("Неверное приветствие"));
    }
    let keys = hello
        .presence
        .ok_or_else(|| invalid("Отсутствует статус"))?;
    let presence = Presence::decode(|key| keys.get(key).cloned().unwrap_or_default())
        .ok_or_else(|| invalid("Неверный статус"))?;
    protocol::write_json(
        &mut incoming.stream,
        &Hello {
            protocol: protocol::HELLO,
            protocol_version: PROTOCOL_VERSION,
            presence: None,
        },
    )?;
    Ok(Peer {
        id: incoming.peer,
        persona: incoming.persona.clone(),
        presence,
        outside: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    #[test]
    fn release_558_presence_frame() {
        let p = Presence {
            player_name: "Bridge_test".into(),
            minecraft_uuid: "6ed27e4a-4a65-58a0-86d5-7e1c41f1701c".into(),
            pack_hash: "DD01".into(),
            state: "hosting".into(),
            pack_name: " Тестовый мир ".into(),
            release: 558,
            ..Default::default()
        };
        let mut frame = Vec::new();
        protocol::write_json(&mut frame, &p).unwrap();
        assert_eq!(frame.len(), 322);
        assert_eq!(
            format!("{:X}", Sha256::digest(frame)),
            "54DC9DE3AD567180BA86A2BA5980E9C2D2685ABCA1D1C72FBEA0B53C4205B0E7"
        );
    }
    #[test]
    fn launcher_status_is_distinct_from_protocol_and_diagnostic_support() {
        let mut p = Peer {
            id: SteamId::new(76561198000000001).unwrap(),
            persona: "Анна".into(),
            presence: Presence {
                player_name: "анна".into(),
                state: "ingame".into(),
                pack_name: "Wire".into(),
                release: 558,
                ..Default::default()
            },
            outside: false,
        };
        assert_eq!(p.name(), "анна");
        assert_eq!(p.status_for("Сборка"), "Сборка на 558");
        assert!(p.supports_diagnostic_logs());
        p.presence.diagnostic_version = 0;
        assert!(p.compatible());
        assert!(!p.supports_diagnostic_logs());
        p.presence.protocol_version = 0;
        assert!(p.supports_diagnostic_logs());
        assert_eq!(p.status(), "на связи, данные Steam недоступны");
        p.presence.protocol_version = PROTOCOL_VERSION + 1;
        assert!(!p.compatible());
        assert_eq!(p.status(), "нужно обновить лаунчер на 558");
        p.outside = true;
        assert!(!p.supports_diagnostic_logs());
        assert_eq!(p.status_for("Сборка"), "Сборка на 558");
        assert_eq!(p.status_for(""), "В другой игре на 558");
    }
    #[test]
    fn partial_host_presence_does_not_erase_direct_skin_or_pin_it_forever() {
        let id = SteamId::new(76561198000000001).unwrap();
        let mut d = PeerDirectory::default();
        let mut peer = Peer {
            id,
            persona: "Host".into(),
            outside: false,
            presence: Presence {
                minecraft_uuid: crate::minecraft_uuid(id),
                skin_sha256: "A".repeat(64),
                skin_model: "slim".into(),
                ..Default::default()
            },
        };
        d.introduce(peer.clone());
        let t = Instant::now();
        let partial = Presence {
            minecraft_uuid: crate::minecraft_uuid(id),
            state: "hosting".into(),
            ..Default::default()
        };
        d.observe(t, id, "Host".into(), true, t, Some(partial.clone()));
        assert_eq!(
            d.peers[&id].0.presence.skin_sha256,
            peer.presence.skin_sha256
        );
        assert_eq!(d.peers[&id].0.presence.skin_model, "slim");
        assert_eq!(d.peers[&id].0.presence.state, "hosting");
        d.observe(
            t + Duration::from_secs(131),
            id,
            "Host".into(),
            true,
            t,
            Some(partial.clone()),
        );
        assert!(d.peers[&id].0.presence.skin_sha256.is_empty());
        d.introduce(peer.clone());
        peer.presence.skin_sha256.clear();
        d.introduce(peer);
        d.observe(Instant::now(), id, "Host".into(), true, t, Some(partial));
        assert!(d.peers[&id].0.presence.skin_sha256.is_empty());
    }

    #[test]
    fn shared_app_is_not_mistaken_for_a_launcher() {
        let id = SteamId::new(76561198000000001).unwrap();
        let mut d = PeerDirectory::default();
        let t = Instant::now();
        d.observe(t, id, "N".into(), true, t, None);
        assert!(d.peers.is_empty());
        d.observe(t + Duration::from_secs(11), id, "N".into(), true, t, None);
        assert!(d.peers[&id].0.outside);
        d.observe(t, id, "N".into(), true, t, Some(Presence::default()));
        assert!(!d.peers[&id].0.outside);
        d.observe(
            t,
            id,
            "N".into(),
            false,
            t,
            Some(Presence {
                state: "offline".into(),
                ..Default::default()
            }),
        );
        assert!(d.peers.is_empty());
    }
}
