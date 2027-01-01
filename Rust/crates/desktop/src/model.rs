//! Values supplied by the application worker. All IDs are stable, opaque keys.
use std::{path::PathBuf, sync::Arc};

#[derive(Clone, Debug, Default)]
pub struct Choice {
    pub id: String,
    pub label: String,
}

/// The empty route is Steam. Adapter identifiers, never list positions, travel
/// back to the launcher when the user selects a different network.
#[derive(Clone, Debug)]
pub struct Network {
    pub routes: Vec<Choice>,
    pub selected: String,
    pub allow_steam: bool,
    pub auto_files: bool,
    pub status: String,
    pub busy: bool,
    pub friends: Vec<Choice>,
    pub diagnostics: Vec<String>,
    pub probe_status: String,
    pub probe_busy: bool,
    pub share_status: String,
    pub share_busy: bool,
    /// Supplied only after the recipient has accepted the invitation.
    pub received: Option<NetworkInvite>,
}
impl Default for Network {
    fn default() -> Self {
        Self {
            routes: Vec::new(),
            selected: String::new(),
            allow_steam: true,
            auto_files: true,
            status: String::new(),
            busy: false,
            friends: Vec::new(),
            diagnostics: Vec::new(),
            probe_status: String::new(),
            probe_busy: false,
            share_status: String::new(),
            share_busy: false,
            received: None,
        }
    }
}

#[derive(Clone)]
pub struct NetworkCredentials {
    pub name: String,
    pub password: String,
}

#[derive(Clone)]
pub struct NetworkInvite {
    pub sender: String,
    pub name: String,
    pub password: String,
    pub sequence: u64,
}

impl std::fmt::Debug for NetworkCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NetworkCredentials [private]")
    }
}

impl std::fmt::Debug for NetworkInvite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NetworkInvite [private]")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vpn {
    Radmin,
    Hamachi,
}

#[derive(Clone, Debug, Default)]
pub struct ModNode {
    pub name: String,
    pub version: String,
    pub url: Option<String>,
    pub children: Vec<ModNode>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Requirements {
    Low,
    #[default]
    Medium,
    High,
}

#[derive(Clone, Debug, Default)]
pub struct Card {
    pub id: String,
    pub group: String,
    pub name: String,
    pub version: String,
    pub summary: String,
    pub description: String,
    pub requirements: Requirements,
    pub preview: Arc<[u8]>,
    pub added: bool,
    pub playtime: String,
    pub deferred: bool,
    pub mods_title: String,
    /// Use one unnamed group for a flat list.
    pub groups: Vec<(String, Vec<ModNode>)>,
    pub libraries: Vec<ModNode>,
}

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub caption: String,
    /// None for idle, a negative value for indeterminate, or a fraction 0..1.
    pub fraction: Option<f32>,
    pub dots: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Message {
    /// Allocate a new, nonzero sequence for every distinct notification.
    pub sequence: u64,
    pub title: String,
    pub detail: String,
    pub toast: bool,
    /// Empty for notices. One caption per response otherwise.
    pub buttons: Vec<String>,
    pub default_button: Option<usize>,
}

#[derive(Eq, PartialEq, Clone, Copy)]
pub(crate) enum Dialog {
    Notice,
    ReceiveWorld,
    ReceivePack,
    Preset,
    RemovePack,
    RemoveWorld,
    ConfirmBatch,
}
impl Message {
    pub(crate) fn dialog(&self) -> Dialog {
        match self.buttons.first().map(String::as_str) {
            Some("Принять") if self.title == "Принять мир от друга?" => {
                Dialog::ReceiveWorld
            }
            Some("Принять") => Dialog::ReceivePack,
            Some("Заменить") => Dialog::Preset,
            Some("Удалить мир" | "Удалить все миры") => Dialog::RemoveWorld,
            Some("Убрать из списка" | "Удалить сборку" | "Удалить сборку с мирами") => {
                Dialog::RemovePack
            }
            Some("Удалить") => Dialog::ConfirmBatch,
            _ => Dialog::Notice,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct FileStats {
    pub id: u64,
    pub route: String,
    pub speed: String,
    pub fraction: f32,
    pub sending: bool,
    pub finished: bool,
}
#[derive(Clone, Debug, Default)]
pub struct Model {
    pub file_stats: [FileStats; 3],
    pub release: u32,
    /// PNG in the launcher image. Empty for windows without a backdrop.
    pub background: &'static [u8],
    pub placement: PathBuf,
    pub name: String,
    pub memory_gb: u32,
    pub max_memory_gb: u32,
    pub recommended_gb: Option<u32>,
    pub memory_hint: String,
    pub skin_hint: String,
    pub preset_hint: String,
    pub packs: Vec<Choice>,
    pub selected_pack: String,
    pub worlds: Vec<Choice>,
    pub selected_world: String,
    pub personal: Vec<Choice>,
    pub peers: Vec<Choice>,
    /// Still listed, but not eligible to receive worlds or packs.
    pub unavailable_peers: Vec<String>,
    pub diagnostic_peers: Vec<Choice>,
    pub steam_name: Option<String>,
    /// Steamworks has not been materialized yet on a portable first run.
    pub steam_deferred: bool,
    /// Display only. Some("") means a live client with no reliable local name.
    pub steam_preview: Option<String>,
    pub steam_hint: String,
    pub network: Network,
    pub changelog: Arc<[(String, String)]>,
    pub library: Arc<[Card]>,
    pub loading_library: bool,
    pub total_playtime: String,
    pub maintenance: String,
    pub play: Progress,
    pub play_hint: String,
    pub checking_pack: bool,
    pub update: Progress,
    pub world_transfer: Progress,
    pub pack_transfer: Progress,
    pub preparing: bool,
    pub running: bool,
    pub busy: bool,
    pub can_play: bool,
    pub can_update: bool,
    pub can_preset: bool,
    pub can_remove_pack: bool,
    pub selected_pack_installed: bool,
    pub can_change_library: bool,
    pub can_send_world: bool,
    pub can_send_pack: bool,
    pub can_send_report: bool,
    pub message: Option<Message>,
    /// Worker increments only after a confirmed Stored response.
    pub reports_delivered: u64,
    /// Advance only when the user accepts an incoming personal pack.
    pub pack_offers_accepted: u64,
    pub close: bool,
}

#[derive(Clone, Debug)]
pub enum Action {
    /// Emitted once, after the first successful Direct2D EndDraw.
    Ready,
    MaintenancePresented,
    CardDetails(String),
    Play {
        editing_name: bool,
    },
    Update,
    SelectPack(String),
    SelectWorld(String),
    SaveName(String),
    SetMemory(u32),
    SelectSkin(PathBuf),
    ApplyPreset,
    RefreshNetwork,
    CheckNetwork,
    WatchNetwork(bool),
    ProbeNetwork {
        peer: String,
    },
    ShareNetwork {
        peer: String,
        credentials: NetworkCredentials,
    },
    DismissInvite(u64),
    AutoFiles(bool),
    SelectNetwork {
        id: String,
        allow_steam: bool,
    },
    InstallVpn(Vpn),
    ToggleMembership(String),
    RemovePack(String),
    RemovePersonal(String),
    RemoveWorld(String),
    SendWorld {
        id: String,
        peer: String,
    },
    SendPack {
        id: String,
        peer: String,
    },
    SendReport {
        peer: String,
        text: String,
    },
    OpenLink(String),
    Answer {
        sequence: u64,
        button: Option<usize>,
    },
    Close,
}

impl Model {
    pub(crate) fn steam_status(&self) -> String {
        if self.steam_deferred && self.steam_name.is_none() {
            return match self.steam_preview.as_deref() {
                None => "Нет подключения Steam".into(),
                Some("") => "Steam запущен".into(),
                Some(name) => format!("Steam: {name}"),
            };
        }
        self.steam_name.as_ref().map_or_else(
            || "Нет подключения Steam".into(),
            |name| format!("Steam: {name}"),
        )
    }
}

#[test]
fn empty_persona_is_not_a_disconnect() {
    let mut model = Model::default();
    assert_eq!(model.steam_status(), "Нет подключения Steam");
    model.steam_name = Some(String::new());
    assert_eq!(model.steam_status(), "Steam: ");
    model.steam_name = Some("Игрок".into());
    assert_eq!(model.steam_status(), "Steam: Игрок");
}
