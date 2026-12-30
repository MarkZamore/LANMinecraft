//! Explicit local QA. The source tree is read-only. No Steam mod or real account enters this JVM.
use super::*;
use crate::{LaunchRequest,prepare};
use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows,GetClassNameW,GetWindowThreadProcessId,IsWindowVisible,PostMessageW,WM_CLOSE};
use serde_json::Value;
#[path="qa_exit.rs"]
mod qa_exit;

fn seed(source:&Path,root:&Path,mode:&str)->Result<()>{
    let launcher=root.join("Launcher");
    let pack=root.join(format!("Packs/Проверка {mode}"));
    let index=match mode{"legacyfabric"=>0,"forge"=>1,"fabric"|"vanilla"|"quilt"=>2,"neoforge"=>3,"fabric21"=>4,_=>bail!("Unknown test")};
    let fixture=crate::reference();
    let extra=serde_json::json!({"descriptor":{"schemaVersion":1,"minecraftVersion":"1.21.1","loader":{"type":"fabric","version":"0.19.5"}},
        "descriptorHash":"ba809b3b17b68de6164d9be7b93596c11502b53cf3a833a2dd82e36282a54cc3"});
    let descriptor=if index==4{&extra}else{&fixture["receipts"][index]};
    let major=match index{0|1=>17,4=>21,_=>25};
    let mut size=0u64;
    let mut copy=|rel:&str,target:&Path,hash:&str|->Result<()>{
        safe_join(root,target.strip_prefix(root)?)?;
        if matches(target,None,Some(hash)){return Ok(())}
        let src=safe_join(source,Path::new(rel))?;
        ensure!(hash_file(&src,false)?==hash,"Исходный файл не прошёл проверку {rel}");
        size+=src.metadata()?.len();
        ensure!(size<2<<30,"Превышен размер исходных данных");
        fs::create_dir_all(target.parent().unwrap())?;
        fs::copy(src,target)?;
        Ok(())
    };
    let catalog="Components/catalog.json";
    let value=json_file(&safe_join(source,Path::new(catalog))?,16<<20)?;
    let raw=value["catalogJson"].as_str().context("Missing catalog")?;
    ensure!(value["catalogSha256"]==sha256(raw.as_bytes()));
    write_json(&launcher.join(catalog),&value)?;
    let doc:Value=serde_json::from_str(raw)?;
    for a in doc["artifacts"].as_array().unwrap().iter().filter(|a|matches!(a["id"].as_str(),Some("native-interop"|"notice-overlay"|"identity-adapter"))){
        let rel=format!("Components/objects/{}/{}",text(a,"sha256")?,text(a,"fileName")?);
        copy(&rel,&launcher.join(&rel),text(a,"sha256")?)?;
    }
    if let Some(transport)=crate::catalog::transport(&doc["steamCatalog"],text(&descriptor["descriptor"],"minecraftVersion")?,if mode=="fabric21"{"fabric"}else{mode},false){
        let hash=text(transport,"sha256")?;
        let id=transport["cacheFileId"].as_u64().unwrap_or(u64::from_str_radix(&hash[..15],16)?+1);
        let rel=format!("ManagedComponents/e4steam/{id}/{}",text(transport,"fileName")?);
        copy(&rel,&launcher.join(&rel),hash)?;
    }
    let pin=doc["javaCatalog"]["releases"].as_array().unwrap().iter().find(|p|p["majorVersion"]==major).context("Нет Java 17")?;
    let rel=format!("ManagedComponents/java-runtime/{}/{}",text(pin,"runtimeId")?.replace('+',"_"),text(pin,"archiveFileName")?);
    copy(&rel,&launcher.join(&rel),text(pin,"archiveSha256")?)?;

    let receipts=safe_join(source,Path::new("PackRuntimes"))?;
    for item in fs::read_dir(&receipts)?{
        let rel=Path::new(&item?.file_name()).join(".portable-runtime.json");
        let Ok(receipt)=json_file(&safe_join(&receipts,&rel)?,32<<20)else{continue};
        if receipt["descriptorHash"]!=descriptor["descriptorHash"]{continue}
        for (name,row) in receipt["files"].as_object().unwrap(){
            // This global manifest is refreshed by unrelated packs and is irrelevant offline.
            if !name.starts_with("Shared/")||name=="Shared/versions/version_manifest_v2.json"{continue}
            if mode=="fabric21"&&!name.starts_with("Shared/assets/objects/"){continue}
            copy(name,&launcher.join(name),text(row,"sha256")?)?;
        }
        if mode=="legacyfabric"{
            let jar="Shared/versions/1.6.4/1.6.4.jar";
            copy(jar,&pack.join(text(&descriptor["descriptor"],"clientJar")?),text(&receipt["files"][jar],"sha256")?)?;
        }
        if mode=="forge"{
            for (rel,hash) in [
                ("Shared/libraries/net/minecraft/client/1.20.1-20230612.114412/client-1.20.1-20230612.114412-srg.jar","e2e940fe7ca0a9fba5a5c11ad2cf3e2f7df91bbf51d12af22cdde7af18adc344"),
                ("Shared/libraries/net/minecraft/client/1.20.1-20230612.114412/client-1.20.1-20230612.114412-mappings.txt","67bfc33ef0c7103f002d6ac134f8eddd3d67e2ce45d266e83816d1a2e2c9b01d"),
                ("Shared/libraries/de/oceanlabs/mcp/mcp_config/1.20.1-20230612.114412/mcp_config-1.20.1-20230612.114412-mappings-merged.txt","43660881d0a5fff41cbde7a818726a8c950c39b1380b65cbc3b2d3290963bff1"),
            ]{copy(rel,&launcher.join(rel),hash)?;}
            let version="1.20.1-47.4.29";
            let rel=format!("Shared/installers/forge/{version}/forge-{version}-installer.jar");
            let sidecar=format!("{rel}.verified-sha1");
            let expected=String::from_utf8(read(&safe_join(source,Path::new(&sidecar))?,1024)?)?;
            let expected=expected.trim();
            verify_hex(expected,40)?;
            let original=safe_join(source,Path::new(&rel))?;
            ensure!(matches(&original,None,Some(expected)));
            let dest=launcher.join(&rel);
            copy(&rel,&dest,&hash_file(&original,false)?)?;
            fs::write(launcher.join(sidecar),expected)?;
            let (info,_)=crate::loaders::installer_info(&dest)?;
            for lib in crate::loaders::companions(&source.join("Shared"),&info,version)?{
                ensure!(lib.valid(),"Missing FML module");
                let rel=lib.dest.strip_prefix(source)?;
                copy(&rel.to_string_lossy(),&launcher.join(rel),&hash_file(&lib.dest,false)?)?;
            }
        }
        let mut manifest=descriptor["descriptor"].clone();
        if mode=="vanilla"{manifest["loader"]=serde_json::json!({"type":"vanilla"});}
        if mode=="quilt"{manifest["loader"]=serde_json::json!({"type":"quilt","version":std::env::var("LM_RUNTIME_QUILT")?});}
        write_json(&pack.join("portable-pack.json"),&manifest)?;
        eprintln!("Copied and verified {size} bytes. No mutable player files.");
        return Ok(())
    }
    bail!("Нет исходной квитанции")
}

async fn close_game(game:&mut RunningGame,mc:&Path)->Result<()>{
    let started=Instant::now();
    let mut appeared=None;
    game.mark_playtime_ready("local-runtime-test")?;
    ensure!(live_sessions(mc)?.iter().any(|s|s.process_id==game.id()&&s.playtime_repository.as_deref()==Some("local-runtime-test")));
    loop{
        if let Some(exit)=game.child.try_wait()?{bail!("Early JVM exit {exit}")}
        let pid=game.id();
        let visible=if std::env::var_os("LM_RUNTIME_EXIT_DIAGNOSTIC").is_some(){
            // A GUI call may wait for the JVM. Keep the debug event thread pumping.
            let root=mc.to_owned();
            tokio::task::spawn_blocking(move||crate::placement::Tracker::new(&root).tick(pid)).await?
        }else{game.tracker.tick(pid)};
        if visible&&appeared.get_or_insert_with(||{eprintln!("Window after {:?}",started.elapsed());Instant::now()}).elapsed()>Duration::from_secs(10){
            use windows_sys::Win32::Foundation::HWND;
            unsafe extern "system" fn close(hwnd:HWND,expected:isize)->i32{
                // SAFETY: the Child is still owned and not exited. Ignore all unrelated windows.
                unsafe{
                    let mut actual=0;
                    if GetWindowThreadProcessId(hwnd,&mut actual)!=0&&actual==expected as u32&&IsWindowVisible(hwnd)!=0{
                        let mut buf=[0;128];
                        let n=GetClassNameW(hwnd,buf.as_mut_ptr(),128).clamp(0,128)as usize;
                        let name=String::from_utf16_lossy(&buf[..n]);
                        if name.starts_with("LWJGL")||name.starts_with("GLFW")||name.starts_with("SDL"){
                            eprintln!("Renderer class {name}");
                            if name=="LWJGL"&&std::env::var("LM_RUNTIME_MENU_EXIT").as_deref()==Ok("1"){
                                use windows_sys::Win32::UI::WindowsAndMessaging::*;
                                let mut rc=windows_sys::Win32::Foundation::RECT::default();
                                if GetClientRect(hwnd,&mut rc)!=0{
                                    let (x,y)=(rc.right/2+51,rc.bottom/4+48+72+12+10);
                                    eprintln!("Client {}x{} menu Quit {x} {y}",rc.right,rc.bottom);
                                    let pos=(x+(y<<16)) as isize;
                                    PostMessageW(hwnd,WM_MOUSEMOVE,0,pos);
                                    std::thread::sleep(Duration::from_millis(400));
                                    PostMessageW(hwnd,WM_LBUTTONDOWN,1,pos);
                                    std::thread::sleep(Duration::from_millis(100));
                                    PostMessageW(hwnd,WM_LBUTTONUP,0,pos);
                                }
                            }else{PostMessageW(hwnd,WM_CLOSE,0,0);}
                        }
                    }
                }
                1
            }
            // SAFETY: enumeration is synchronous and the callback takes a numeric PID.
            eprintln!("Requesting game exit after {:?}",started.elapsed());
            tokio::task::spawn_blocking(move||unsafe{
                use windows_sys::Win32::UI::HiDpi::*;
                let previous=SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                EnumWindows(Some(close),pid as isize);
                if !previous.is_null(){SetThreadDpiAwarenessContext(previous);}
            }).await?;
            let status=tokio::time::timeout(Duration::from_secs(20),game.child.wait()).await??;
            ensure!(status.success(),"Exit {status}");
            eprintln!("Game window visible for 10 seconds. Normal exit {status}.");
            return Ok(())
        }
        ensure!(started.elapsed()<Duration::from_secs(70),"No visible game window");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

async fn check(source:&Path,mc:&Path,mode:&str)->Result<()>{
    seed(source,mc,mode)?;
    let instance=mc.join(format!("Personal/Instances/Проверка {mode}"));
    fs::create_dir_all(&instance)?;
    fs::write(instance.join("options.txt"),"guiScale:1\nmusic:0.0\nsound:0.0\n")?;
    let request=||{
        let mut r=LaunchRequest::new(mc,mc.join(format!("Packs/Проверка {mode}")),&instance,"ExamplePlayer","12345678-1234-4234-8234-123456789012",0,2);
        r.offline=!matches!(mode,"quilt"|"fabric21")||std::env::var("LM_RUNTIME_INSTALL_LOADER").as_deref()!=Ok("0.30.2");
        r.window_size=Some((854,480));
        r.extra_jvm.push(format!("-XX:ErrorFile={}",mc.join("java-error.log").display()));
        r
    };
    let before=Instant::now();
    let prepared=prepare(request(),|p|if p.label=="Проверка адаптера"{eprintln!("{} {}/{}",p.label,p.done,p.total);}).await?;
    eprintln!("Java {} {}",prepared.java_major,prepared.profile_id);
    eprintln!("Initial prepare {:?}",before.elapsed());
    drop(prepared);
    let before=Instant::now();
    let mut next=request();
    next.offline=true;
    let mut prepared=prepare(next,|_|{}).await?;
    eprintln!("Repeat prepare {:?}",before.elapsed());
    let mods=instance.join("mods");
    // Deliberately exclude the Steam transport from this UI-only smoke test.
    if mods.exists(){
        for entry in fs::read_dir(&mods)?{
            let name=entry?.file_name();
            ensure!(name.to_string_lossy().starts_with("e4steam-"));
            fs::remove_file(safe_join(&mods,Path::new(&name))?)?;
        }
    }
    if mode=="legacyfabric"&&std::env::var("LM_RUNTIME_SKIP_OVERLAY").as_deref()==Ok("1"){
        use std::os::windows::process::CommandExt;
        let original=&prepared.command;
        let mut control=std::process::Command::new(original.get_program());
        control.args(original.get_args().filter(|s|!s.to_string_lossy().ends_with("launcher-notice-agent.jar")));
        for (name,value) in original.get_envs(){
            if let Some(v)=value{control.env(name,v);}else{control.env_remove(name);}
        }
        control.current_dir(&instance).creation_flags(0x08000000);
        prepared.command=control;
        eprintln!("Differential control without the overlay agent");
    }
    let _trace=qa_exit::trace(&mut prepared.command);
    let mut game=prepared.start().await?;
    let outcome=close_game(&mut game,mc).await;
    if outcome.is_err(){let _=game.child.kill().await;}
    game.forget();
    outcome?;
    ensure!(live_sessions(mc)?.is_empty());
    Ok(())
}

#[test]
#[ignore="Explicit scratch only. Starts the specified local client without transport or account"]
fn offline_game_window()->Result<()>{
    let root=PathBuf::from(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).unwrap().to_path_buf();
    let parent=safe_join(&root,Path::new("artifacts/agent-runs/rust-migration/runtime"))?;
    ensure!(parent.parent().unwrap().join("RUN.json").is_file());
    ensure!(std::env::var("LM_RUNTIME_RUN_GAME").as_deref()==Ok("1"));
    let source=PathBuf::from(std::env::var_os("LM_RUNTIME_REFERENCE_SHARED").context("Missing reference path")?);
    let mode=std::env::var("LM_RUNTIME_PROFILE")?;
    segment(&mode)?;
    let scratch=if std::env::var("LM_RUNTIME_REUSE").as_deref()==Ok("1"){
        let path=safe_join(&parent,Path::new("Игра QA"))?;
        let owner=path.join(".runtime-qa");
        if !path.exists(){fs::create_dir(&path)?;fs::write(&owner,b"lm-runtime-qa")?;}
        ensure!(fs::read(owner)?==b"lm-runtime-qa");
        path
    }else{OwnedPath::directory(&parent,"Игра QA")?.release()};
    let transient=(std::env::var("LM_RUNTIME_REUSE").as_deref()!=Ok("1")).then(||OwnedPath(scratch.clone()));
    let mc=safe_join(&scratch,Path::new("Minecraft"))?;
    let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let result=runtime.block_on(check(source.parent().context("Missing Launcher")?,&mc,&mode));
    if result.is_err()&&let Ok(log)=fs::read_to_string(mc.join(format!("Personal/Instances/Проверка {mode}/logs/launcher-console.log"))){
        for line in log.lines().rev().take(15).collect::<Vec<_>>().into_iter().rev(){eprintln!("{line}");}
    }
    if let Ok(log)=fs::read(mc.join("java-error.log")){
        for line in String::from_utf8_lossy(&log).lines().take(14){eprintln!("{line}");}
    }
    drop(transient);
    result
}
