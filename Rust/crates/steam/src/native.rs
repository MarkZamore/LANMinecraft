//! Steamworks SDK 1.60, Windows x64 flat ABI. This module owns every SDK
//! pointer, allocation and callback. Nothing borrowed from Steam crosses it.
use crate::{Account, Friend, SteamId};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString, OsString, c_char, c_void},
    fs::{File, OpenOptions},
    io::{self, Read},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FreeLibrary, HMODULE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::FILE_SHARE_READ,
    System::{
        Diagnostics::ToolHelp::*, LibraryLoader::*, RemoteDesktop::ProcessIdToSessionId,
        Threading::*,
    },
};

const SHA: &str = "1add7f151fa644870a735ae86e68d1f019f296130d8e7c0a7ed3ecc7482dccbc";
const LENGTH: u64 = 300_392;
const IMMEDIATE: i32 = 4;
static OWNED: AtomicBool = AtomicBool::new(false);
type Ptr = *mut c_void;
type Text = *const c_char;
type Identity = [u8; 136];

#[repr(C)]
#[derive(Default)]
struct Game {
    id: u64,
    ip: u32,
    port: u16,
    query: u16,
    lobby: u64,
}
#[repr(C)]
#[derive(Default)]
struct Callback {
    user: i32,
    kind: i32,
    data: *const u8,
    len: i32,
}
#[repr(C)]
struct Message {
    payload: *const u8,
    size: i32,
    conn: u32,
    identity: Identity,
    rest: [u64; 8],
}
#[repr(C)]
struct ConnectionInfo {
    identity: Identity,
    user: i64,
    listen: u32,
    addr: [u8; 24],
    relay: u32,
    state: i32,
    end_reason: i32,
    debug: [u8; 128],
    description: [u8; 128],
    flags: i32,
    rest: [u8; 252],
}
#[repr(C)]
struct RelayStatus {
    availability: i32,
    measuring: i32,
    network: i32,
    any: i32,
    message: [u8; 256],
}
#[repr(C)]
struct Changed {
    conn: u32,
    info: ConnectionInfo,
    old: i32,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct Status {
    pub state: i32,
    pub ping: i32,
    local_quality: f32,
    pub quality: f32,
    rates: [f32; 4],
    pub rate: i32,
    unreliable: i32,
    pub pending: i32,
    unacked: i32,
    queue: i64,
    reserved: [u32; 16],
}
const _: () = {
    assert!(size_of::<Game>() == 24);
    assert!(size_of::<Callback>() == 24);
    assert!(size_of::<Message>() == 216);
    assert!(size_of::<Changed>() == 712);
    assert!(std::mem::offset_of!(Changed, info) == 8);
    assert!(std::mem::offset_of!(ConnectionInfo, state) == 176);
    assert!(size_of::<Status>() == 120);
    assert!(size_of::<RelayStatus>() == 272);
    assert!(std::mem::offset_of!(ConnectionInfo, flags) == 440);
    assert!(std::mem::offset_of!(Status, pending) == 40);
};

struct Library {
    module: HMODULE,
    _lease: File,
}
impl Library {
    fn load(path: &Path) -> Result<Self, String> {
        if !path.is_absolute()
            || !path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("steam_api64.dll"))
        {
            return Err("Ожидался полный путь к steam_api64.dll".into());
        }
        let path = path.canonicalize().map_err(|e| e.to_string())?;
        // Refuse write and delete sharing for the entire lease. Verify before
        // mapping the DLL, and never fall back to the working directory.
        let mut lease = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .map_err(|e| e.to_string())?;
        if lease.metadata().map_err(|e| e.to_string())?.len() != LENGTH {
            return Err("Неверный размер Steam Native".into());
        }
        let mut data = Vec::with_capacity(LENGTH as usize);
        lease.read_to_end(&mut data).map_err(|e| e.to_string())?;
        if format!("{:x}", Sha256::digest(&data)) != SHA {
            return Err("Повреждён компонент Steam Native".into());
        }
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: verified absolute path with a trailing NUL and pinned bytes.
        let module =
            unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return Err(io::Error::last_os_error().to_string());
        }
        let library = Self {
            module,
            _lease: lease,
        };
        let mut buf = vec![0u16; 32768];
        // SAFETY: module is live and buf has the advertised capacity.
        let len =
            unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if len == 0
            || len >= buf.len()
            || PathBuf::from(OsString::from_wide(&buf[..len]))
                .canonicalize()
                .ok()
                .as_ref()
                != Some(&path)
        {
            return Err("Windows загрузила Steam Native из другого каталога".into());
        }
        Ok(library)
    }
}
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: exactly one release for our successful LoadLibraryExW.
        unsafe {
            FreeLibrary(self.module);
        }
    }
}

macro_rules! functions {
    ($($name:ident : $symbol:literal ($($arg:ty),*) -> $ret:ty;)+) => {
        struct Api {$( $name:unsafe extern "C" fn($($arg),*)->$ret, )+ _library:Library}
        impl Api {
            fn load(dll:&Path)->Result<Self,String>{
                let lib=Library::load(dll)?;
                Ok(Self {
                    $($name:{
                        // SAFETY: all signatures are fixed to the verified SDK
                        // version. The table retains the module until shutdown.
                        let addr=unsafe{GetProcAddress(lib.module,concat!($symbol,"\0").as_ptr())}
                            .ok_or_else(||format!("Нет экспорта {}",$symbol))?;
                        unsafe{std::mem::transmute::<unsafe extern "system" fn()->isize,unsafe extern "C" fn($($arg),*)->$ret>(addr)}
                    },)+
                    _library:lib
                })
            }
        }
    };
}

functions! {
    init:"SteamAPI_InitFlat"(*mut c_char)->i32;
    shutdown:"SteamAPI_Shutdown"()->();
    running:"SteamAPI_IsSteamRunning"()->bool;
    dispatch:"SteamAPI_ManualDispatch_Init"()->();
    pipe:"SteamAPI_GetHSteamPipe"()->i32;
    run:"SteamAPI_ManualDispatch_RunFrame"(i32)->();
    next:"SteamAPI_ManualDispatch_GetNextCallback"(i32,*mut Callback)->bool;
    free:"SteamAPI_ManualDispatch_FreeLastCallback"(i32)->();
    user:"SteamAPI_SteamUser_v023"()->Ptr;
    friends:"SteamAPI_SteamFriends_v017"()->Ptr;
    sockets:"SteamAPI_SteamNetworkingSockets_SteamAPI_v012"()->Ptr;
    net:"SteamAPI_SteamNetworkingUtils_SteamAPI_v004"()->Ptr;
    logged_on:"SteamAPI_ISteamUser_BLoggedOn"(Ptr)->bool;
    id:"SteamAPI_ISteamUser_GetSteamID"(Ptr)->u64;
    persona:"SteamAPI_ISteamFriends_GetPersonaName"(Ptr)->Text;
    count:"SteamAPI_ISteamFriends_GetFriendCount"(Ptr,i32)->i32;
    index:"SteamAPI_ISteamFriends_GetFriendByIndex"(Ptr,i32,i32)->u64;
    friend_name:"SteamAPI_ISteamFriends_GetFriendPersonaName"(Ptr,u64)->Text;
    game:"SteamAPI_ISteamFriends_GetFriendGamePlayed"(Ptr,u64,*mut Game)->bool;
    friend:"SteamAPI_ISteamFriends_HasFriend"(Ptr,u64,i32)->bool;
    request:"SteamAPI_ISteamFriends_RequestFriendRichPresence"(Ptr,u64)->();
    presence:"SteamAPI_ISteamFriends_GetFriendRichPresence"(Ptr,u64,Text)->Text;
    publish:"SteamAPI_ISteamFriends_SetRichPresence"(Ptr,Text,Text)->bool;
    relay:"SteamAPI_ISteamNetworkingUtils_InitRelayNetworkAccess"(Ptr)->();
    relay_status:"SteamAPI_ISteamNetworkingUtils_GetRelayNetworkStatus"(Ptr,*mut RelayStatus)->i32;
    connection_info:"SteamAPI_ISteamNetworkingSockets_GetConnectionInfo"(Ptr,u32,*mut ConnectionInfo)->bool;
    config:"SteamAPI_ISteamNetworkingUtils_SetConfigValue"(Ptr,i32,i32,isize,i32,*const i32)->bool;
    listen:"SteamAPI_ISteamNetworkingSockets_CreateListenSocketP2P"(Ptr,i32,i32,Ptr)->u32;
    stop:"SteamAPI_ISteamNetworkingSockets_CloseListenSocket"(Ptr,u32)->bool;
    set_id:"SteamAPI_SteamNetworkingIdentity_SetSteamID64"(*mut Identity,u64)->();
    get_id:"SteamAPI_SteamNetworkingIdentity_GetSteamID64"(*const Identity)->u64;
    dial:"SteamAPI_ISteamNetworkingSockets_ConnectP2P"(Ptr,*const Identity,i32,i32,Ptr)->u32;
    accept:"SteamAPI_ISteamNetworkingSockets_AcceptConnection"(Ptr,u32)->i32;
    close:"SteamAPI_ISteamNetworkingSockets_CloseConnection"(Ptr,u32,i32,Text,bool)->bool;
    status:"SteamAPI_ISteamNetworkingSockets_GetConnectionRealTimeStatus"(Ptr,u32,*mut Status,i32,Ptr)->i32;
    send:"SteamAPI_ISteamNetworkingSockets_SendMessageToConnection"(Ptr,u32,*const u8,u32,i32,*mut i64)->i32;
    recv:"SteamAPI_ISteamNetworkingSockets_ReceiveMessagesOnConnection"(Ptr,u32,*mut *mut Message,i32)->i32;
    release:"SteamAPI_SteamNetworkingMessage_t_Release"(*mut Message)->();
}

pub(crate) fn steam_process() -> Option<u32> {
    // SAFETY: ToolHelp initializes entries of the supplied size. The snapshot
    // is closed once, including the no-process and enumeration-error cases.
    unsafe {
        let mut session = 0;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session) == 0 {
            return None;
        }
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut entry);
        let mut found = None;
        while ok != 0 {
            let pid = entry.th32ProcessID;
            let mut s = 0;
            if entry.szExeFile[9] == 0
                && String::from_utf16_lossy(&entry.szExeFile[..9]).eq_ignore_ascii_case("steam.exe")
                && ProcessIdToSessionId(pid, &mut s) != 0
                && s == session
            {
                found = Some(pid);
                break;
            }
            ok = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
        found
    }
}

pub(crate) fn steam_logs() -> Option<PathBuf> {
    let pid = steam_process()?;
    let mut buf = vec![0u16; 32768];
    let mut size = buf.len() as u32;
    // SAFETY: opened with read-only query permission; close regardless of result.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) != 0;
        CloseHandle(handle);
        if !ok {
            return None;
        }
    }
    Some(
        PathBuf::from(OsString::from_wide(&buf[..size as usize]))
            .parent()?
            .join("logs"),
    )
}

struct Owner;
impl Owner {
    fn acquire() -> Result<Self, String> {
        OWNED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self)
            .map_err(|_| "Сессия Steam уже открыта.".to_owned())
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        OWNED.store(false, Ordering::Release);
    }
}

pub(crate) enum Event {
    Server(i32),
    Connection {
        conn: u32,
        peer: Option<SteamId>,
        listen: u32,
        state: i32,
        reason: String,
    },
}

pub(crate) struct Native {
    api: Api,
    pipe: i32,
    user: Ptr,
    friends: Ptr,
    sockets: Ptr,
    net: Ptr,
    _owner: Owner,
}

impl Drop for Native {
    fn drop(&mut self) {
        // SAFETY: Native exists only after a successful InitFlat.
        unsafe {
            (self.api.shutdown)();
        }
    }
}

unsafe fn copy_text(ptr: Text) -> String {
    // SAFETY: immediate copy of the SDK's borrowed, NUL-terminated UTF-8 text.
    if ptr.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

pub fn verify_native(dll: &Path) -> Result<(), String> {
    Api::load(dll).map(drop)
}

impl Native {
    pub fn init(dll: &Path) -> Result<Self, String> {
        let owner = Owner::acquire()?;
        if steam_process().is_none() {
            return Err("Steam не запущен. Запустите Steam и войдите в аккаунт; лаунчер подключится автоматически.".into());
        }
        let api = Api::load(dll)?;
        let mut error = [0i8; 1024];
        // SAFETY: on Windows process environment updates are synchronized.
        // The SDK reads them before InitFlat, and Java is configured separately.
        unsafe {
            std::env::set_var("SteamAppId", "480");
            std::env::set_var("SteamGameId", "480");
            std::env::set_var("SteamNoOverlayUIDrawing", "1");
            if (api.init)(error.as_mut_ptr()) != 0 {
                let bytes = error
                    .iter()
                    .take_while(|&&v| v != 0)
                    .map(|&v| v as u8)
                    .collect::<Vec<_>>();
                return Err(format!(
                    "Не удалось подключиться к Steam: {}",
                    String::from_utf8_lossy(&bytes)
                ));
            }
            (api.dispatch)();
            let sdk = Self {
                pipe: (api.pipe)(),
                user: (api.user)(),
                friends: (api.friends)(),
                sockets: (api.sockets)(),
                net: (api.net)(),
                api,
                _owner: owner,
            };
            if sdk.pipe == 0
                || [sdk.user, sdk.friends, sdk.sockets, sdk.net]
                    .iter()
                    .any(|p| p.is_null())
            {
                return Err("Steam не предоставил интерфейсы SDK 1.60.".into());
            }
            (sdk.api.relay)(sdk.net);
            Ok(sdk)
        }
    }

    pub fn running(&self) -> bool {
        unsafe { (self.api.running)() }
    }
    pub fn account(&self) -> Option<Account> {
        // SAFETY: all interfaces are checked on initialization, and the
        // non-Send owner keeps this API alive on its one dispatch thread.
        unsafe {
            if !(self.api.logged_on)(self.user) {
                return None;
            }
            let id = SteamId::new((self.api.id)(self.user))?;
            Some(Account::new(
                id,
                copy_text((self.api.persona)(self.friends)),
            ))
        }
    }
    pub fn friend(&self, id: SteamId) -> bool {
        unsafe { (self.api.friend)(self.friends, id.get(), IMMEDIATE) }
    }
    pub fn lobby(&self, id: SteamId) -> u64 {
        let mut game = Game::default();
        if unsafe { (self.api.game)(self.friends, id.get(), &mut game) }
            && game.id & 0xff_ffff == u64::from(crate::APP_ID)
        {
            game.lobby
        } else {
            0
        }
    }
    pub fn relay(&self) -> (i32, i32, String) {
        // SAFETY: this C output structure contains only integer fields.
        let mut info: RelayStatus = unsafe { std::mem::zeroed() };
        let status = unsafe { (self.api.relay_status)(self.net, &mut info) };
        let end = info
            .message
            .iter()
            .position(|&v| v == 0)
            .unwrap_or(info.message.len());
        (
            status,
            info.network,
            String::from_utf8_lossy(&info.message[..end]).into_owned(),
        )
    }
    pub fn route(&self, h: u32) -> String {
        let Some(status) = self.status(h) else {
            return "route unknown".into();
        };
        // SAFETY: prezeroed integer-only output with size checked against SDK 1.60.
        let mut info: ConnectionInfo = unsafe { std::mem::zeroed() };
        let route = if !unsafe { (self.api.connection_info)(self.sockets, h, &mut info) } {
            "unknown".into()
        } else if info.flags & 16 != 0 {
            format!("relay {}", info.relay)
        } else {
            "direct".into()
        };
        format!(
            "{route}, ping {} ms, quality {:.2}, pending {} B, sendRate {} KB/s",
            status.ping,
            status.local_quality,
            status.pending,
            status.rate / 1024
        )
    }
    pub fn persona(&self, id: SteamId) -> String {
        let name = unsafe { copy_text((self.api.friend_name)(self.friends, id.get())) };
        if name.trim().is_empty() {
            id.to_string()
        } else {
            name
        }
    }
    pub fn friends(&self) -> Vec<Friend> {
        let count = unsafe { (self.api.count)(self.friends, IMMEDIATE) };
        (0..count)
            .filter_map(|i| {
                let id = SteamId::new(unsafe { (self.api.index)(self.friends, i, IMMEDIATE) })?;
                let mut game = Game::default();
                let played = unsafe { (self.api.game)(self.friends, id.get(), &mut game) };
                Some(Friend {
                    id,
                    persona: self.persona(id),
                    in_shared_app: played && game.id & 0xff_ffff == u64::from(crate::APP_ID),
                })
            })
            .collect()
    }
    pub fn request(&self, id: SteamId) {
        unsafe { (self.api.request)(self.friends, id.get()) }
    }
    pub fn presence(&self, id: SteamId, key: &str) -> String {
        let Ok(key) = CString::new(key) else {
            return String::new();
        };
        unsafe { copy_text((self.api.presence)(self.friends, id.get(), key.as_ptr())) }
    }
    pub fn publish(&self, key: &str, value: &str) -> bool {
        let (Ok(k), Ok(v)) = (CString::new(key), CString::new(value)) else {
            return false;
        };
        unsafe { (self.api.publish)(self.friends, k.as_ptr(), v.as_ptr()) }
    }

    pub fn events(&self) -> Vec<Event> {
        let mut events = Vec::new();
        let mut msg = Callback::default();
        // SAFETY: callback data are copied before the next SDK call frees it.
        // Check size and read unaligned as dispatch payloads are byte arrays.
        unsafe {
            (self.api.run)(self.pipe);
            while (self.api.next)(self.pipe, &mut msg) {
                if !msg.data.is_null() {
                    match msg.kind {
                        101 => events.push(Event::Server(1)),
                        102 | 103 if msg.len >= 4 => {
                            events.push(Event::Server(msg.data.cast::<i32>().read_unaligned()))
                        }
                        1221 if msg.len as i64 >= size_of::<Changed>() as i64 => {
                            // C++ does not promise to initialize unused storage
                            // or the tail of a NUL-terminated debug string.
                            let change = msg.data.cast::<Changed>();
                            let info = &raw const (*change).info;
                            let debug = (&raw const (*info).debug).cast::<u8>();
                            let mut len = 0;
                            while len < 128 && *debug.add(len) != 0 {
                                len += 1;
                            }
                            let reason =
                                String::from_utf8_lossy(std::slice::from_raw_parts(debug, len))
                                    .into_owned();
                            events.push(Event::Connection {
                                conn: (&raw const (*change).conn).read_unaligned(),
                                peer: SteamId::new((self.api.get_id)(&raw const (*info).identity)),
                                listen: (&raw const (*info).listen).read_unaligned(),
                                state: (&raw const (*info).state).read_unaligned(),
                                reason,
                            });
                        }
                        _ => {}
                    }
                }
                (self.api.free)(self.pipe);
            }
        }
        events
    }

    pub fn configure(&self, conn: u32, key: i32, value: i32) -> bool {
        unsafe {
            (self.api.config)(
                self.net,
                key,
                if conn == 0 { 1 } else { 4 },
                conn as isize,
                1,
                &value,
            )
        }
    }
    pub fn listen(&self, port: i32) -> u32 {
        unsafe { (self.api.listen)(self.sockets, port, 0, null_mut()) }
    }
    pub fn stop(&self, socket: u32) {
        unsafe {
            (self.api.stop)(self.sockets, socket);
        }
    }
    pub fn dial(&self, id: SteamId, port: i32) -> u32 {
        let mut identity = [0; 136];
        unsafe {
            (self.api.set_id)(&mut identity, id.get());
            (self.api.dial)(self.sockets, &identity, port, 0, null_mut())
        }
    }
    pub fn accept(&self, conn: u32) -> bool {
        unsafe { (self.api.accept)(self.sockets, conn) == 1 }
    }
    pub fn close(&self, conn: u32, linger: bool) {
        unsafe {
            (self.api.close)(self.sockets, conn, 0, null(), linger);
        }
    }
    pub fn status(&self, conn: u32) -> Option<Status> {
        let mut status = Status::default();
        (unsafe { (self.api.status)(self.sockets, conn, &mut status, 0, null_mut()) } == 1)
            .then_some(status)
    }
    pub fn send(&self, conn: u32, bytes: &[u8]) -> io::Result<bool> {
        let size = u32::try_from(bytes.len()).map_err(crate::protocol::invalid)?;
        let mut seq = 0;
        match unsafe { (self.api.send)(self.sockets, conn, bytes.as_ptr(), size, 8, &mut seq) } {
            1 => Ok(true),
            25 => Ok(false),
            res => Err(io::Error::other(format!(
                "Steam не отправил сообщение ({res})"
            ))),
        }
    }
    pub fn recv(&self, conn: u32, peer: SteamId) -> io::Result<Option<Vec<u8>>> {
        let mut ptr = null_mut();
        // SAFETY: request one message and release exactly once. Its buffer
        // remains owned by Steam until the copy has finished.
        unsafe {
            match (self.api.recv)(self.sockets, conn, &mut ptr, 1) {
                0 => return Ok(None),
                1 if !ptr.is_null() => {}
                _ => return Err(io::Error::other("Steam закрыл соединение")),
            }
            let size = (*ptr).size;
            let payload = (*ptr).payload;
            let result = if (*ptr).conn == conn
                && (self.api.get_id)(&raw const (*ptr).identity) == peer.get()
                && (1..=512 * 1024).contains(&size)
                && !payload.is_null()
            {
                Ok(Some(
                    std::slice::from_raw_parts(payload, size as usize).to_vec(),
                ))
            } else {
                Err(crate::protocol::invalid("Неверное сообщение Steam"))
            };
            (self.api.release)(ptr);
            result
        }
    }
}
