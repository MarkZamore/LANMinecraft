//! First process of tools/Test-RustSingleInstance.ps1. The real guard and
//! desktop host run without starting the game controller, SDK or updater.

use std::ffi::c_void;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[link(name = "user32")]
unsafe extern "system" {
    fn GetThreadDesktop(thread: u32) -> *mut c_void;
    fn GetUserObjectInformationW(
        handle: *mut c_void,
        index: i32,
        data: *mut c_void,
        len: u32,
        used: *mut u32,
    ) -> i32;
}

fn test_desktop(name: &str) -> bool {
    name.strip_prefix("LANMinecraft-B05-")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()))
}

#[test]
fn single_instance_host() {
    assert!(!test_desktop("Default"));
    assert!(!test_desktop("LANMinecraft-B05-a"));
    assert!(test_desktop(
        "LANMinecraft-B05-0123456789abcdef0123456789abcdef"
    ));
    let mut name = [0u16; 256];
    let mut used = 0;
    // SAFETY: the thread's borrowed desktop handle remains valid during the
    // query. UOI_NAME returns a NUL-terminated string into the supplied buffer.
    unsafe {
        let desktop = GetThreadDesktop(super::GetCurrentThreadId());
        assert!(!desktop.is_null());
        assert_ne!(
            GetUserObjectInformationW(desktop, 2, name.as_mut_ptr().cast(), 512, &mut used),
            0
        );
    }
    let len = name.iter().position(|&c| c == 0).unwrap();
    if !test_desktop(&String::from_utf16_lossy(&name[..len])) {
        return;
    }
    let _guard = super::SingleInstance::acquire()
        .expect("Windows guard")
        .expect("stand already in use");
    let (_tx, rx) = std::sync::mpsc::channel();
    let closed = Arc::new(AtomicBool::new(false));
    let signal = closed.clone();
    lm_desktop::run_with(
        lm_desktop::Model::default(),
        move |action| {
            if matches!(action, lm_desktop::Action::Close) {
                signal.store(true, Ordering::Release);
            }
        },
        rx,
    )
    .expect("isolated launcher window");
    assert!(closed.load(Ordering::Acquire), "no orderly desktop close");
}
