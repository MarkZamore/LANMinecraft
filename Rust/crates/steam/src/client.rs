use crate::{
    Account, Friend, SteamId,
    native::{Event, Native},
    transport::{PeerNetwork, Pump},
};
use std::{
    path::Path,
    time::{Duration, Instant},
};

const PERIOD: Duration = Duration::from_secs(5);
pub struct SteamClient {
    pub(crate) sdk: Native,
    account: Account,
    friends: Vec<Friend>,
    pub(crate) pump: Pump,
    check: Instant,
    status: Session,
}

struct Session {
    confirmed: bool,
    lost: Option<i32>,
    reconnecting: Option<Instant>,
}
impl Session {
    fn check(
        &mut self,
        now: Instant,
        running: bool,
        current: Option<SteamId>,
        expected: SteamId,
    ) -> Result<(), String> {
        if !running && self.confirmed {
            return Err("Steam закрылся или выполнен выход из аккаунта. После входа лаунчер подключится автоматически.".into());
        }
        self.confirmed |= running;
        match current {
            Some(id) if id != expected => Err(
                "Steam вошёл в другой аккаунт. Лаунчер подключится к нему автоматически.".into(),
            ),
            Some(_) => {
                if self.reconnecting.take().is_some() {
                    self.lost = None;
                }
                Ok(())
            }
            None if self.lost.is_none() && self.reconnecting.is_none() => {
                Err("Выполнен выход из Steam.".into())
            }
            None => {
                let since = self.reconnecting.get_or_insert(now);
                if now.duration_since(*since) >= Duration::from_secs(120) {
                    return Err("Steam пока не подключился к своим серверам. Лаунчер продолжает подключаться автоматически.".into());
                }
                Ok(())
            }
        }
    }
}

impl SteamClient {
    pub fn connect(dll: &Path) -> Result<Self, String> {
        let sdk = Native::init(dll)?;
        let account=sdk.account().ok_or("Steam запущен, но вход в аккаунт не выполнен. Войдите в Steam; лаунчер подключится автоматически.")?;
        let status = Session {
            confirmed: sdk.running(),
            lost: None,
            reconnecting: None,
        };
        let friends = sdk.friends();
        Ok(Self {
            sdk,
            account,
            friends,
            pump: Pump::new(),
            check: Instant::now() + PERIOD,
            status,
        })
    }
    pub fn account(&self) -> &Account {
        &self.account
    }
    pub fn friends(&self) -> Vec<Friend> {
        self.friends.clone()
    }
    pub fn friend_count(&self) -> usize {
        self.friends.len()
    }
    pub fn start_listening(&mut self) -> Result<(), String> {
        self.pump.listen(&self.sdk)
    }
    pub fn network(&self) -> PeerNetwork {
        self.pump.network.clone()
    }
    pub fn ready(&self) -> bool {
        self.status.reconnecting.is_none()
    }
    pub fn status_message(&self) -> Option<&'static str> {
        self.status.reconnecting?;
        Some(if matches!(self.status.lost, Some(6 | 34 | 50)) {
            "В этот аккаунт Steam вошли на другом компьютере. Войдите в Steam снова, и лаунчер вернётся сам."
        } else {
            "Нет связи с серверами Steam. Лаунчер ждёт, пока Steam подключится снова, и вернётся сам."
        })
    }
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pump.warnings)
    }
    pub fn pump_interval(&self) -> Duration {
        Duration::from_millis(if self.pump.busy() { 1 } else { 50 })
    }
    /// On a terminal error, drop the session before the next automated retry.
    pub fn pump_callbacks(&mut self) -> Result<(), String> {
        let now = Instant::now();
        for event in self.sdk.events() {
            match event {
                Event::Server(code) => {
                    self.status.lost = (code != 1).then_some(code);
                    self.check = now;
                }
                Event::Connection {
                    conn,
                    peer,
                    listen,
                    state,
                    reason,
                } => self
                    .pump
                    .event(&self.sdk, conn, peer, listen, state, reason),
            }
        }
        if now >= self.check {
            self.check = now + PERIOD;
            let current = self.sdk.account();
            self.status.check(
                now,
                self.sdk.running(),
                current.as_ref().map(|a| a.id),
                self.account.id,
            )?;
            if let Some(account) = current {
                self.account = account;
                self.friends = self.sdk.friends();
            }
        }
        if self.ready() {
            self.pump.step(&self.sdk);
        }
        Ok(())
    }
    pub fn connected_peers(&self) -> Vec<SteamId> {
        self.pump.connected().collect()
    }
    pub fn request_presence(&self, id: SteamId) {
        if self.ready() {
            self.sdk.request(id);
        }
    }
    pub(crate) fn set_key(&self, key: &str, value: &str) -> bool {
        self.ready() && self.sdk.publish(key, value)
    }
    pub(crate) fn read_key(&self, id: SteamId, key: &str) -> String {
        self.sdk.presence(id, key)
    }
}
impl Drop for SteamClient {
    fn drop(&mut self) {
        self.pump.shutdown(&self.sdk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transient_server_loss_keeps_user_for_two_minutes_only() {
        let now = Instant::now();
        let id = SteamId::new(76561198000000001).unwrap();
        let mut s = Session {
            confirmed: false,
            lost: Some(34),
            reconnecting: None,
        };
        s.check(now, false, None, id).unwrap();
        s.check(now + Duration::from_secs(119), false, None, id)
            .unwrap();
        assert!(
            s.check(now + Duration::from_secs(120), false, None, id)
                .is_err()
        );
    }
    #[test]
    fn account_change_or_confirmed_exit_ends_session() {
        let now = Instant::now();
        let id = SteamId::new(76561198000000001).unwrap();
        let mut s = Session {
            confirmed: false,
            lost: None,
            reconnecting: None,
        };
        s.check(now, false, Some(id), id).unwrap();
        s.check(now, true, Some(id), id).unwrap();
        assert!(s.check(now, false, Some(id), id).is_err());
        assert!(s.check(now, true, SteamId::new(id.get() + 1), id).is_err());
    }
}
