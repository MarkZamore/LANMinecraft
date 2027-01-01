//! Private, versioned Steam control messages. Secrets only follow explicit consent.
use super::*;
use crate::{
    net_adapters::{self, Adapter},
    net_probe,
};
use lm_desktop::{NetworkCredentials, NetworkInvite};
use serde_json::json;
use std::io::{Read, Write};
use tokio::runtime::Handle;

fn read<T: serde::de::DeserializeOwned>(s: &mut impl Read) -> Result<T> {
    serde_json::from_slice(&protocol::read_bounded(s, 8192)?)
        .map_err(|_| anyhow::anyhow!("Некорректный ответ друга"))
}
fn credentials(name: String, password: String) -> Result<NetworkCredentials> {
    let valid = |s: &str| {
        s.bytes()
            .all(|b| b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789".contains(&b))
    };
    ensure!(
        name.len() == 13
            && name.strip_prefix("MC-").is_some_and(valid)
            && password.len() == 20
            && valid(&password),
        "Неверный формат приглашения"
    );
    Ok(NetworkCredentials { name, password })
}
fn request(s: &mut (impl Read + Write), secret: Option<NetworkCredentials>) -> Result<bool> {
    let header = if secret.is_some() {
        json!({"protocol":protocol::NETWORK,"operation":"share"})
    } else {
        json!({"protocol":protocol::NETWORK,"operation":"probe","probeVersion":2})
    };
    protocol::write_json(s, &header)?;
    if !read::<bool>(s)? {
        return Ok(false);
    }
    if let Some(c) = secret {
        let c = credentials(c.name, c.password)?;
        protocol::write_json(s, &(c.name, c.password))?;
        return read(s);
    }
    Ok(true)
}
// Map only our own messages. Do not echo raw I/O errors or an offer supplied
// by a remote peer into the interface or the bug report.
fn probe_problem(error: &anyhow::Error) -> String {
    match error.to_string().as_str(){
 "Нет маршрута к другу через выбранный адаптер."=>"Windows выбрала другую сеть. Проверьте маршрут VPN до друга.",
 "Проверьте, что оба игрока выбрали адреса одной версии IP."=>"Проверьте адреса подключения. Оба игрока должны использовать IPv4 или оба IPv6.",
 "Время проверки сети истекло."=>"За 20 секунд проверку завершить не удалось. Проверьте доступность входящих подключений.",
 "Сеть отключена или недоступна. Проверьте выбранное подключение."=>"Выбранная сеть отключена. Обновите список подключений.",
 "Не удалось подключиться к другу"|"Нет соединения с другом"=>"Steam работает, но прямое соединение не установлено. Проверьте сеть и брандмауэр.",
 _=>"Связь не подтверждена. Проверьте Steam, версию лаунчера и выбранную сеть у обоих игроков."
 }.to_owned()
}
fn resolve(route: Option<Adapter>) -> Result<Adapter> {
    let all = net_adapters::list()?;
    route
        .context("Сначала выберите сеть.")?
        .game_choice(&all)
        .resolve(&all)
}
enum Outcome {
    Status(String),
    Invite(String, NetworkCredentials),
}
impl Controller {
    fn begin_network(
        &mut self,
        share: bool,
        job: impl FnOnce(Handle, Queue) -> Result<Outcome> + Send + 'static,
    ) -> Result<()> {
        let owner = self.account.as_ref().context("Требуется Steam")?.id;
        let n = &mut self.model.network;
        ensure!(
            !n.probe_busy && !n.share_busy,
            "Дождитесь завершения операции"
        );
        let status = "Ожидание ответа…".to_owned();
        if share {
            n.share_busy = true;
            n.share_status = status;
        } else {
            n.probe_busy = true;
            n.probe_status = status;
        }
        let tx = self.tx.clone();
        let h = self.workers.clone();
        self.workers.spawn_blocking(move || {
            let result = job(h, tx.clone());
            tx.post(move |app| {
                if app.closing || app.account.as_ref().is_none_or(|a| a.id != owner) {
                    return Ok(());
                }
                let message = match result {
                    Ok(Outcome::Status(text)) => text,
                    Ok(Outcome::Invite(sender, c)) => {
                        app.toast(
                            "Приглашение в сеть".into(),
                            format!("{sender} · Откройте настройки сети"),
                        );
                        app.model.network.received = Some(NetworkInvite {
                            sender,
                            name: c.name,
                            password: c.password,
                            sequence: app.last_sequence(),
                        });
                        "Приглашение получено.".into()
                    }
                    Err(_) if share => {
                        "Передача не подтверждена. Проверьте Steam и версию друга.".into()
                    }
                    Err(error) => probe_problem(&error),
                };
                let n = &mut app.model.network;
                if share {
                    n.share_busy = false;
                    n.share_status = message
                } else {
                    n.probe_busy = false;
                    n.probe_status = message
                }
                Ok(())
            })
        });
        Ok(())
    }
    fn adapter(&self) -> Option<Adapter> {
        serde_json::from_value(self.settings.data["lanRoute"].clone()).ok()
    }
    pub(crate) fn network_send(
        &mut self,
        peer: &str,
        secret: Option<NetworkCredentials>,
    ) -> Result<()> {
        let (id, network) = self.receiver(peer, true)?;
        let share = secret.is_some();
        let route = self.adapter();
        ensure!(share || route.is_some(), "Сначала выберите сеть.");
        self.begin_network(share, move |h, _| {
            let mut s = network.connect(id)?;
            s.set_read_timeout(Duration::from_secs(55));
            if !request(&mut s, secret)? {
                return Ok(Outcome::Status("Запрос отклонён.".into()));
            }
            if share {
                return Ok(Outcome::Status("Друг получил приглашение.".into()));
            }
            let offer: String = read(&mut s)?;
            let adapter = resolve(route)?;
            Ok(Outcome::Status(
                h.block_on(net_probe::guest(&adapter, &offer))?,
            ))
        })
    }
    pub(super) fn network_request(&mut self, data: Incoming) -> Result<()> {
        if data.first.len() > 256 || self.model.network.probe_busy || self.model.network.share_busy
        {
            return Ok(());
        }
        let Ok(header) = serde_json::from_slice::<serde_json::Value>(&data.first) else {
            return Ok(());
        };
        if header["operation"] == "file1" {
            return self.accept_file(data, header["fileVersion"] == 2);
        }
        let route = self.adapter();
        let extended = header["probeVersion"] == 2;
        let (share, title, detail) = match header["operation"].as_str() {
            Some("share") if self.model.network.received.is_none() => (
                true,
                "Получить приглашение?",
                "Друг предлагает прислать имя сети и пароль. Подключение вручную.".to_owned(),
            ),
            Some("probe") if route.is_some() => (
                false,
                "Проверить соединение?",
                format!(
                    "Друг получит адрес адаптера «{}». До {} МиБ в каждую сторону за 20 секунд. Возможны задержки в игре.",
                    route.as_ref().unwrap().name,
                    if extended { 32 } else { 4 }
                ),
            ),
            _ => return Ok(()),
        };
        self.begin_network(share, move |h, tx| {
            let mut s = data.stream;
            let accepted = confirm(
                &tx,
                false,
                format!(
                    "{} · Steam ID {}\n{detail}",
                    data.persona
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(48)
                        .collect::<String>(),
                    data.peer
                ),
                &s,
                Some(title),
            );
            protocol::write_json(&mut s, &accepted)?;
            if !accepted {
                return Ok(Outcome::Status("Запрос отклонён.".into()));
            }
            if share {
                s.set_read_timeout(Duration::from_secs(10));
                let (name, password) = read(&mut s)?;
                let secret = credentials(name, password)?;
                protocol::write_json(&mut s, &true)?;
                return Ok(Outcome::Invite(data.persona, secret));
            }
            let (host, offer) = h.block_on(net_probe::host(&resolve(route)?, extended))?;
            protocol::write_json(&mut s, &offer)?;
            Ok(Outcome::Status(h.block_on(host.run())?))
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Pipe(std::io::Cursor<Vec<u8>>, Vec<u8>);
    impl Read for Pipe {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(b)
        }
    }
    impl Write for Pipe {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.1.write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn probe_problem_never_echoes_an_offer() {
        assert!(!probe_problem(&anyhow::anyhow!("untrusted: PRIVATE")).contains("PRIVATE"));
        assert!(
            probe_problem(&anyhow::anyhow!(
                "Нет маршрута к другу через выбранный адаптер."
            ))
            .contains("другую сеть")
        );
    }
    #[test]
    fn consent_precedes_secret() -> Result<()> {
        for allow in [false, true] {
            let mut p = Pipe::default();
            for b in [allow, true] {
                protocol::write_json(p.0.get_mut(), &b)?;
            }
            let c = credentials("MC-ABCDEF2345".into(), "X".repeat(20))?;
            assert_eq!(request(&mut p, Some(c))?, allow);
            let mut sent = p.1.as_slice();
            assert_eq!(
                read::<serde_json::Value>(&mut sent)?,
                json!({"protocol":protocol::NETWORK,"operation":"share"})
            );
            if allow {
                let (_, pw): (String, String) = read(&mut sent)?;
                assert_eq!(pw, "X".repeat(20))
            }
            assert!(sent.is_empty());
        }
        assert!(credentials("MC-ABCDEF2345".into(), "X".repeat(19) + "\n").is_err());
        Ok(())
    }
}
