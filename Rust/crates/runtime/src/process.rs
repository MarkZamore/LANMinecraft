//! A PID is never enough evidence of process identity.
#[cfg(test)]
#[path = "local_test.rs"]
mod local_test;
use crate::{PreparedGame,placement::Tracker,store::*};
use anyhow::{Context,Result,ensure,bail};
use chrono::{DateTime,Utc};
use lm_io::safe_join;
use serde::{Deserialize,Serialize};
use std::{fs::{self,File},io::{Read,Seek,SeekFrom,Write},path::{Path,PathBuf},
    process::{ExitStatus,Stdio},sync::{Arc,Mutex},time::{Duration,Instant}};
use tokio::io::{AsyncRead, AsyncReadExt};
use windows_sys::Win32::{Foundation::{CloseHandle,FILETIME},System::Threading::*};

#[derive(Clone,Serialize,Deserialize,Debug)]
#[serde(rename_all="PascalCase")]
pub struct GameSession{
    pub process_id:u32,
    pub started_utc:DateTime<Utc>,
    pub pack_relative_path:String,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub playtime_repository:Option<String>,
    #[serde(default)]
    pub component_hashes:Vec<String>,
    #[serde(default)]
    pub component_revision:Option<String>,
}

fn probe(pid:u32)->Result<Option<DateTime<Utc>>>{
    let mut started=FILETIME::default();let mut exited=started;let mut kernel=started;let mut user=started;
    let mut wide=vec![0;32768];let mut count=wide.len()as u32;
    // SAFETY: handle is used only for queries and closed once on every successful open.
    let valid=unsafe{
        let handle=OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION,0,pid);
        if handle.is_null(){
            let error=std::io::Error::last_os_error();
            if error.raw_os_error()==Some(87){return Ok(None)}
            return Err(error.into())
        }
        let ok=GetProcessTimes(handle,&mut started,&mut exited,&mut kernel,&mut user)!=0&&
            QueryFullProcessImageNameW(handle,0,wide.as_mut_ptr(),&mut count)!=0;
        CloseHandle(handle);
        ok
    };
    ensure!(valid,"Не удалось проверить игровой процесс");
    if !Path::new(&String::from_utf16_lossy(&wide[..count as usize])).file_name()
        .is_some_and(|s|s.to_string_lossy().to_ascii_lowercase().starts_with("java")){return Ok(None)}
    let ticks=((started.dwHighDateTime as i64)<<32)|started.dwLowDateTime as i64;
    let unix=ticks-116444736000000000;
    Ok(DateTime::from_timestamp(unix/10_000_000,(unix%10_000_000)as u32*100))
}
pub fn live_sessions(root:&Path)->Result<Vec<GameSession>>{
    let dir=safe_join(root,Path::new("Personal/ClientSessions"))?;
    let mut sessions=Vec::new();
    if !dir.exists(){return Ok(sessions)}
    for item in fs::read_dir(&dir)?{
        let item=item?;
        let path=safe_join(&dir,Path::new(&item.file_name()))?;
        if path.extension().is_none_or(|s|s!="json"){continue}
        let Some(id)=path.file_stem().and_then(|n|n.to_str()).and_then(|n|n.parse::<u32>().ok())else{continue};
        let Some(start)=probe(id)?else{continue};
        let session:GameSession=serde_json::from_value(json_file(&path,1<<20)?)?;
        if id==session.process_id&&(session.started_utc-start).num_milliseconds().unsigned_abs()<1500{
            segment(&session.pack_relative_path)?;
            sessions.push(session);
        }
    }
    Ok(sessions)
}
struct Console{file:Option<File>,bytes:u64,tail:Vec<u8>}
impl Console{
    fn new(instance:&Path)->Result<Self>{
        let logs=safe_join(instance,Path::new("logs"))?;
        fs::create_dir_all(&logs)?;
        let path=safe_join(&logs,Path::new("launcher-console.log"))?;
        if path.exists(){
            let stamp=chrono::Local::now().format("%Y%m%d-%H%M%S");
            let _=fs::rename(&path,logs.join(format!("launcher-console-{stamp}.log")));
        }
        let mut archives:Vec<_>=fs::read_dir(&logs)?.flatten().filter(|entry|{
            let name=entry.file_name();
            let n=name.to_string_lossy();
            n.strip_prefix("launcher-console-").and_then(|s|s.strip_suffix(".log")).is_some_and(|s|s.len()==15&&s.chars().all(|c|c=='-'||c.is_ascii_digit()))
        }).map(|e|e.path()).collect();
        archives.sort();
        for p in archives.iter().rev().skip(5){let _=fs::remove_file(p);}
        Ok(Self{file:File::create_new(path).ok(),bytes:0,tail:Vec::new()})
    }
    fn append(&mut self,bytes:&[u8]){
        self.tail.extend_from_slice(bytes);
        if self.tail.len()>8192{self.tail.drain(..self.tail.len()-8192);}
        if self.bytes+bytes.len()as u64>16<<20{self.file=None;}
        if let Some(file)=&mut self.file{let _=file.write_all(bytes);self.bytes+=bytes.len()as u64;}
    }
}
async fn drain(mut pipe:impl AsyncRead+Unpin,sink:Arc<Mutex<Console>>){
    let mut buf=[0;8192];
    while let Ok(n)=pipe.read(&mut buf).await{
        if n==0{break}
        if let Ok(mut log)=sink.lock(){log.append(&buf[..n]);}
    }
}
pub struct RunningGame{
    child:tokio::process::Child,
    session:GameSession,
    path:PathBuf,
    _args:Option<OwnedPath>,
    instance:PathBuf,
    console:Arc<Mutex<Console>>,
    tracker:Tracker,
    pub notice_directory:Option<PathBuf>,
}
impl PreparedGame{
    pub async fn start(mut self)->Result<RunningGame>{
        let root=&self.request.minecraft;
        let instance=&self.request.instance;
        let console=Arc::new(Mutex::new(Console::new(instance)?));
        self.request.check()?;
        let spawn=|cmd:&mut tokio::process::Command|cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(false).spawn();
        let mut command=tokio::process::Command::from(self.command);
        let child=match spawn(&mut command){
            // CreateProcessW may reject the command even if the estimate was below 32767.
            Err(err) if err.raw_os_error()==Some(206)&&self.argument_file.is_none()=>{
                let (short,file)=crate::arguments::retry_command(command.as_std(),&safe_join(root,Path::new("Launcher"))?,self.java_major,&self.main)?;
                self.argument_file=Some(file);
                self.request.check()?;
                spawn(&mut tokio::process::Command::from(short))
            }
            result=>result,
        };
        let mut child=child
            .map_err(|e|if matches!(e.raw_os_error(),Some(8|14|1450|1455)){anyhow::anyhow!("Windows не хватает памяти для запуска Minecraft. Закройте лишние программы или уменьшите объём памяти для Java.")}else{e.into()})?;
        if let Some(pipe)=child.stdout.take(){tokio::spawn(drain(pipe,console.clone()));}
        if let Some(pipe)=child.stderr.take(){tokio::spawn(drain(pipe,console.clone()));}
        let pid=child.id().context("Процесс Minecraft завершился сразу после запуска")?;
        let setup=(||->Result<(GameSession,PathBuf)>{
            let session=GameSession{process_id:pid,started_utc:probe(pid)?.context("Не удалось проверить время запуска Java")?,
                pack_relative_path:self.request.name()?.to_owned(),component_hashes:self.components.hashes.clone(),
                component_revision:Some(self.components.revision.clone()),playtime_repository:None};
            let path=safe_join(root,Path::new(&format!("Personal/ClientSessions/{pid}.json")))?;
            write_json(&path,&serde_json::to_value(&session)?)?;
            if let Some(dir)=&self.notice_dir{
                let _=write_json(&dir.0.join("session.json"),&serde_json::json!({"ProcessId":pid,"StartedUtcTicks":session.started_utc.timestamp_nanos_opt().unwrap_or_default()/100+621355968000000000i64}));
            }
            self.components.commit()?;
            Ok((session,path))
        })();
        let (session,path)=match setup{Ok(v)=>v,Err(e)=>{let _=child.kill().await;return Err(e)}};
        let mut game=RunningGame{child,session,path,instance:instance.clone(),console,tracker:Tracker::new(root),
            _args:self.argument_file,notice_directory:self.notice_dir.map(OwnedPath::release)};
        if let Ok(exit)=tokio::time::timeout(Duration::from_secs(2),game.child.wait()).await{
            let status=exit?;
            game.forget();
            if game.out_of_memory(){bail!("Minecraft не хватило выделенной памяти ({} ГБ)",self.request.heap_gb);}
            bail!("Minecraft завершился при запуске ({status}). Подробности в logs/launcher-console.log.");
        }
        Ok(game)
    }
}
fn closing_marker(line:&str)->bool{
    static PATTERN:std::sync::OnceLock<Option<regex::Regex>>=std::sync::OnceLock::new();
    PATTERN.get_or_init(||regex::Regex::new(r"^\[\d{2}:\d{2}:\d{2}\] \[[^\]\[]+/INFO\](?: \[[\w.$]+\])?: Closing FML Loader [0-9a-f]+$").ok())
        .as_ref().is_some_and(|r|r.is_match(line))
}
impl RunningGame{
    pub fn id(&self)->u32{self.session.process_id}
    pub fn mark_playtime_ready(&self,repo:&str)->Result<()>{
        ensure!((1..=100).contains(&repo.len())&&!matches!(repo,"."|"..")&&repo.bytes().all(|c|c.is_ascii_alphanumeric()||b"-_.".contains(&c)),"Неизвестный идентификатор сборки");
        let mut session=self.session.clone();
        session.playtime_repository=Some(repo.to_owned());
        write_json(&self.path,&serde_json::to_value(session)?)
    }
    fn forget(&self){
        if let Ok(s)=json_file(&self.path,1<<20).and_then(|v|Ok(serde_json::from_value::<GameSession>(v)?))&&s.started_utc==self.session.started_utc{
            let _=fs::remove_file(&self.path);
        }
        if let Some(dir)=&self.notice_directory{
            for name in ["session.json","notices.properties","style.properties","Roboto-Regular.ttf","Roboto-SemiBold.ttf"]{let _=fs::remove_file(dir.join(name));}
            let _=fs::remove_dir(dir);
        }
    }
    fn tail(&self)->Result<String>{
        let mut file=File::open(safe_join(&self.instance,Path::new("logs/latest.log"))?)?;
        let meta=file.metadata()?;
        ensure!(DateTime::<Utc>::from(meta.modified()?)>=self.session.started_utc,"Журнал предыдущей игры");
        file.seek(SeekFrom::Start(meta.len().saturating_sub(65536)))?;
        let mut buf=Vec::new();file.take(65536).read_to_end(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
    fn out_of_memory(&self)->bool{
        self.console.lock().is_ok_and(|c|String::from_utf8_lossy(&c.tail).contains("OutOfMemoryError"))||
            self.tail().is_ok_and(|s|s.contains("OutOfMemoryError"))
    }
    pub async fn wait(mut self)->Result<ExitStatus>{
        let mut stopping=None;
        let mut checked=Instant::now();
        loop{
            if let Ok(result)=tokio::time::timeout(Duration::from_millis(500),self.child.wait()).await{
                let status=result?;
                self.forget();
                if !status.success()&&self.out_of_memory(){bail!("Minecraft не хватило выделенной памяти");}
                return Ok(status);
            }
            let visible=self.tracker.tick(self.id());
            if visible{stopping=None;}
            if !visible&&checked.elapsed()>=Duration::from_secs(5){
                checked=Instant::now();
                let finished=self.tail().is_ok_and(|s|{
                    let mut lines=s.lines().rev().filter(|s|!s.is_empty());
                    let last=lines.next().unwrap_or_default();
                    closing_marker(last)||last.ends_with("]: Clearing ModLoader")&&lines.next().is_some_and(closing_marker)
                });
                if !finished{stopping=None;}
                else if stopping.get_or_insert_with(Instant::now).elapsed()>=Duration::from_secs(20)&&!self.tracker.tick(self.id()){
                    // Child owns a process handle. Never terminate a process found only by PID.
                    self.child.start_kill()?;
                }
            }
        }
    }
}

#[test]
fn shutdown_requires_the_exact_loader_message(){
    assert!(closing_marker("[20:35:24] [Render thread/INFO]: Closing FML Loader 4d770bcd"));
    assert!(!closing_marker("[20:35:24] [Render thread/INFO]: [CHAT] Closing FML Loader 4d770bcd"));
}
