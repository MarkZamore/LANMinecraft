//! Windows ICU matches 558's ICU CurrentCultureIgnoreCase more closely than
//! NLS for punctuation in mod names. On systems without ICU, use NLS.
use std::{
    cmp::Ordering,
    ffi::{CString, c_void},
    sync::OnceLock,
};
use windows_sys::Win32::{
    Foundation::FreeLibrary,
    Globalization::GetUserDefaultLocaleName,
    System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
};

type Open = unsafe extern "C" fn(*const i8, *mut i32) -> *mut c_void;
type Close = unsafe extern "C" fn(*mut c_void);
type SetStrength = unsafe extern "C" fn(*mut c_void, i32);
type Compare = unsafe extern "C" fn(*const c_void, *const i8, i32, *const i8, i32, *mut i32) -> i32;
struct Api {
    open: Open,
    close: Close,
    set: SetStrength,
    compare: Compare,
}
impl Api {
    fn load() -> Option<Self> {
        // SAFETY: resolve only the documented C ABI exports of the Windows
        // system ICU DLL. The one successful reference lives for the process
        // so worker TLS destructors can close collators without unloading it.
        unsafe {
            let module = LoadLibraryExW(
                windows_sys::w!("icu.dll"),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            if module.is_null() {
                return None;
            }
            let (Some(open), Some(close), Some(set), Some(compare)) = (
                GetProcAddress(module, c"ucol_open".as_ptr().cast()),
                GetProcAddress(module, c"ucol_close".as_ptr().cast()),
                GetProcAddress(module, c"ucol_setStrength".as_ptr().cast()),
                GetProcAddress(module, c"ucol_strcollUTF8".as_ptr().cast()),
            ) else {
                FreeLibrary(module);
                return None;
            };
            Some(Self {
                open: std::mem::transmute::<unsafe extern "system" fn() -> isize, Open>(open),
                close: std::mem::transmute::<unsafe extern "system" fn() -> isize, Close>(close),
                set: std::mem::transmute::<unsafe extern "system" fn() -> isize, SetStrength>(set),
                compare: std::mem::transmute::<unsafe extern "system" fn() -> isize, Compare>(
                    compare,
                ),
            })
        }
    }
}
struct Collator {
    api: &'static Api,
    handle: *mut c_void,
}
impl Collator {
    fn open() -> Option<Self> {
        static ICU: OnceLock<Option<Api>> = OnceLock::new();
        let api = ICU.get_or_init(Api::load).as_ref()?;
        let mut locale = [0u16; 85];
        // SAFETY: counted local buffer. The returned count includes the NUL.
        let n = unsafe { GetUserDefaultLocaleName(locale.as_mut_ptr(), locale.len() as i32) };
        if n <= 1 {
            return None;
        }
        let name = CString::new(String::from_utf16(&locale[..n as usize - 1]).ok()?).ok()?;
        let mut status = 0;
        // SAFETY: valid locale C string and writable ICU status. A collator
        // belongs exclusively to this thread until its Drop.
        unsafe {
            let handle = (api.open)(name.as_ptr(), &mut status);
            if handle.is_null() {
                return None;
            }
            let collator = Self { api, handle };
            if status > 0 {
                return None;
            }
            const UCOL_SECONDARY: i32 = 1;
            (api.set)(handle, UCOL_SECONDARY);
            Some(collator)
        }
    }
    fn compare(&self, a: &str, b: &str) -> Option<Ordering> {
        let mut status = 0;
        // SAFETY: both inputs are live UTF-8 slices, counted in bytes.
        let result = unsafe {
            (self.api.compare)(
                self.handle,
                a.as_ptr().cast(),
                a.len().try_into().ok()?,
                b.as_ptr().cast(),
                b.len().try_into().ok()?,
                &mut status,
            )
        };
        (status <= 0).then(|| result.cmp(&0))
    }
}
impl Drop for Collator {
    fn drop(&mut self) {
        // SAFETY: only this owner closes the successful ucol_open handle.
        unsafe { (self.api.close)(self.handle) }
    }
}
pub(super) fn icu(a: &str, b: &str) -> Option<Ordering> {
    thread_local! {static COLLATOR:Option<Collator>=Collator::open();}
    COLLATOR.with(|c| c.as_ref()?.compare(a, b))
}

#[cfg(all(test, reference_qa))]
#[test]
fn punctuation_and_case_match_the_558_ru_ru_reference() {
    assert_eq!(
        icu("Sable-Collision damage", "Sable: Floaters"),
        Some(Ordering::Less)
    );
    assert_eq!(icu("Мод", "мод"), Some(Ordering::Equal));
    assert_eq!(icu("abc", "ABC"), Some(Ordering::Equal));
}
