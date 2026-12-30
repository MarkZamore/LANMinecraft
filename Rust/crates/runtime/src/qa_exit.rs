//! Optional crash attribution for the isolated test child. No attachment,
//! memory reads, dumps or interaction with any pre-existing process.
use std::{os::windows::process::CommandExt, process::Command, time::Duration};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::GetFinalPathNameByHandleW,
    System::{Diagnostics::Debug::*, Threading::DEBUG_ONLY_THIS_PROCESS},
};

pub fn trace(command: &mut Command) -> Option<tokio::task::JoinHandle<()>> {
    if std::env::var("LM_RUNTIME_EXIT_DIAGNOSTIC").as_deref() != Ok("1") {
        return None;
    }
    command.creation_flags(0x08000000 | DEBUG_ONLY_THIS_PROCESS);
    Some(tokio::spawn(async move {
        let mut modules = std::collections::BTreeMap::new();
        loop {
            if !dispatch(&mut modules) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }))
}
fn filename(file: HANDLE) -> String {
    let mut path = [0u16; 1024];
    if file.is_null() {
        return String::new();
    }
    // SAFETY: this is the debugger's file handle, and its output is bounded.
    let n = unsafe {
        let n = GetFinalPathNameByHandleW(file, path.as_mut_ptr(), 1024, 0);
        CloseHandle(file);
        n
    };
    let name = String::from_utf16_lossy(&path[..n.min(1024) as usize]);
    name.rsplit('\\').next().unwrap_or_default().to_owned()
}
fn dispatch(modules: &mut std::collections::BTreeMap<usize, String>) -> bool {
    let mut event = DEBUG_EVENT::default();
    // SAFETY: the single-threaded test runtime creates the debuggee and polls
    // its events on that same OS thread. The discriminant selects the union arm.
    unsafe {
        while WaitForDebugEvent(&mut event, 0) != 0 {
            let mut status = DBG_CONTINUE;
            match event.dwDebugEventCode {
                CREATE_PROCESS_DEBUG_EVENT => {
                    let info = event.u.CreateProcessInfo;
                    modules.insert(info.lpBaseOfImage as usize, filename(info.hFile));
                }
                LOAD_DLL_DEBUG_EVENT => {
                    let info = event.u.LoadDll;
                    modules.insert(info.lpBaseOfDll as usize, filename(info.hFile));
                }
                UNLOAD_DLL_DEBUG_EVENT => {
                    modules.remove(&(event.u.UnloadDll.lpBaseOfDll as usize));
                }
                EXCEPTION_DEBUG_EVENT => {
                    let info = event.u.Exception;
                    let err = info.ExceptionRecord;
                    if err.ExceptionCode != EXCEPTION_BREAKPOINT {
                        status = DBG_EXCEPTION_NOT_HANDLED;
                        if info.dwFirstChance == 0
                            || err.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
                        {
                            let address = err.ExceptionAddress as usize;
                            if let Some((&base, name)) = modules.range(..=address).next_back()
                                && address - base < 128 << 20
                            {
                                eprintln!(
                                    "JVM exception {:08x}, {}+{:x}, first={}",
                                    err.ExceptionCode,
                                    name,
                                    address - base,
                                    info.dwFirstChance
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
            ContinueDebugEvent(event.dwProcessId, event.dwThreadId, status);
            if event.dwDebugEventCode == EXIT_PROCESS_DEBUG_EVENT {
                return false;
            }
        }
    }
    true
}
