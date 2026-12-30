//! UI Automation server for the Direct2D client area. COM clients may outlive
//! the HWND. They only see immutable frame data and post stable IDs for the UI
//! thread to revalidate. No UI references or pointers cross this boundary.
#![allow(non_snake_case, non_upper_case_globals)]
#[cfg(test)]
mod tests;
use super::*;
use crate::scene::accessibility::{Item, Kind};
use std::{
    ptr::null_mut,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU32, Ordering},
    },
};
use windows::{
    Win32::{
        System::{
            Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement},
            Variant::{VARIANT, VT_I4},
        },
        UI::Accessibility::*,
    },
    core::{Error, HRESULT, IUnknown, Interface, implement},
};

pub(super) const ACTION: u32 = WM_APP + 15;
pub(super) fn requested(l: LPARAM) -> bool {
    l.0 as i32 == UiaRootObjectId
}
pub(super) fn respond(
    hwnd: HWND,
    w: WPARAM,
    l: LPARAM,
    provider: &IRawElementProviderSimple,
) -> LRESULT {
    unsafe { UiaReturnRawElementProvider(hwnd, w, l, provider) }
}

fn unavailable() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}
fn disabled() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTENABLED as i32))
}

#[derive(Clone)]
struct Entry {
    id: u32,
    item: Item,
}
struct Frame {
    scale: f32,
    items: Vec<Entry>,
}
struct Tree {
    hwnd: usize,
    frame: RwLock<Option<Frame>>,
}
impl Tree {
    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as _)
    }
    fn read<T>(&self, f: impl FnOnce(&Frame) -> WinResult<T>) -> WinResult<T> {
        let guard = self.frame.read().map_err(|_| unavailable())?;
        f(guard.as_ref().ok_or_else(unavailable)?)
    }
    fn item(&self, id: u32) -> WinResult<Item> {
        self.read(|frame| {
            frame
                .items
                .iter()
                .find(|entry| entry.id == id)
                .map(|entry| entry.item.clone())
                .ok_or_else(unavailable)
        })
    }
}

pub(super) struct Session {
    tree: Arc<Tree>,
    root: IRawElementProviderSimple,
}

impl Host {
    pub(super) fn provider(&mut self, hwnd: HWND, scale: f32) -> IRawElementProviderSimple {
        if self.accessibility.is_none() {
            let tree = Arc::new(Tree {
                hwnd: hwnd.0 as usize,
                frame: RwLock::new(Some(Frame {
                    items: Vec::new(),
                    scale,
                })),
            });
            let root = Root(Provider::new(&tree, 0)).into();
            let session = Session { tree, root };
            session.refresh(&self.ui, scale);
            self.accessibility = Some(session);
        }
        self.accessibility.as_ref().unwrap().root.clone()
    }
}

impl Session {
    pub(super) fn action(&self, w: WPARAM) -> Option<Item> {
        let item = self.tree.item(w.0.try_into().ok()?).ok()?;
        (item.enabled && unsafe { IsWindowEnabled(self.tree.hwnd()) }.as_bool()).then_some(item)
    }
    pub(super) fn refresh(&self, ui: &Ui, scale: f32) {
        static NEXT_ID: AtomicU32 = AtomicU32::new(1);
        let items = ui.accessible_items();
        let Ok(mut guard) = self.tree.frame.write() else {
            return;
        };
        let Some(old) = guard.as_ref() else { return };
        let mut changed = items.len() != old.items.len();
        let old_focus = old.items.iter().find(|e| e.item.focused).map(|e| e.id);
        let items: Vec<_> = items
            .into_iter()
            .enumerate()
            .map(|(index, item)| {
                let id = if let Some(previous) = old
                    .items
                    .get(index)
                    .filter(|old| old.item.same_control(&item))
                {
                    previous.id
                } else {
                    changed = true;
                    NEXT_ID.fetch_add(1, Ordering::Relaxed)
                };
                Entry { id, item }
            })
            .collect();
        let focus = items.iter().find(|e| e.item.focused).map(|e| e.id);
        *guard = Some(Frame { items, scale });
        drop(guard);
        // An event can synchronously call back into the provider.
        unsafe {
            if (changed || focus != old_focus) && UiaClientsAreListening().as_bool() {
                if changed {
                    let _ = UiaRaiseStructureChangedEvent(
                        &self.root,
                        StructureChangeType_ChildrenInvalidated,
                        null_mut(),
                        0,
                    );
                }
                if let Some(id) =
                    focus.filter(|_| focus != old_focus && GetFocus() == self.tree.hwnd())
                {
                    let node: IRawElementProviderSimple =
                        ChildProvider(Provider::new(&self.tree, id)).into();
                    let _ = UiaRaiseAutomationEvent(&node, UIA_AutomationFocusChangedEventId);
                }
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(mut frame) = self.tree.frame.write() {
            *frame = None;
        }
        unsafe {
            let _ = UiaDisconnectProvider(&self.root);
            let _ = UiaReturnRawElementProvider(self.tree.hwnd(), WPARAM(0), LPARAM(0), None);
        }
    }
}

#[derive(Clone)]
struct Provider {
    tree: Arc<Tree>,
    id: u32,
}
impl Provider {
    fn new(tree: &Arc<Tree>, id: u32) -> Self {
        Self {
            tree: tree.clone(),
            id,
        }
    }
    fn fragment(&self, id: u32) -> IRawElementProviderFragment {
        let p = Self::new(&self.tree, id);
        if id == 0 {
            Root(p).into()
        } else {
            ChildProvider(p).into()
        }
    }
    fn property(&self, property: UIA_PROPERTY_ID) -> WinResult<VARIANT> {
        if self.id == 0 {
            return Ok(VARIANT::default());
        }
        let item = self.tree.item(self.id)?;
        Ok(match property {
            UIA_ControlTypePropertyId => match item.kind {
                Kind::Heading | Kind::Text => UIA_TextControlTypeId,
                Kind::Button => UIA_ButtonControlTypeId,
                Kind::Edit => UIA_EditControlTypeId,
                Kind::Combo => UIA_ComboBoxControlTypeId,
                Kind::Option => UIA_ListItemControlTypeId,
                Kind::Link => UIA_HyperlinkControlTypeId,
            }
            .0
            .into(),
            UIA_HeadingLevelPropertyId if item.kind == Kind::Heading => HeadingLevel2.0.into(),
            UIA_NamePropertyId => item.name.as_str().into(),
            UIA_HelpTextPropertyId => item.hint.as_str().into(),
            UIA_IsContentElementPropertyId | UIA_IsControlElementPropertyId => true.into(),
            UIA_IsKeyboardFocusablePropertyId => (item.focusable() && item.enabled).into(),
            UIA_HasKeyboardFocusPropertyId => {
                (item.focused && unsafe { GetFocus() } == self.tree.hwnd()).into()
            }
            UIA_IsInvokePatternAvailablePropertyId => item.invokes().into(),
            UIA_IsEnabledPropertyId => {
                (item.enabled && unsafe { IsWindowEnabled(self.tree.hwnd()) }.as_bool()).into()
            }
            UIA_IsOffscreenPropertyId => (item.area.w <= 0.
                || item.area.h <= 0.
                || unsafe { IsIconic(self.tree.hwnd()) }.as_bool())
            .into(),
            _ => VARIANT::default(),
        })
    }

    fn navigate(&self, d: NavigateDirection) -> WinResult<IRawElementProviderFragment> {
        let id = self.tree.read(|frame| {
            let items = &frame.items;
            if self.id == 0 {
                return match d {
                    NavigateDirection_FirstChild => items.first(),
                    NavigateDirection_LastChild => items.last(),
                    _ => None,
                }
                .map(|e| e.id)
                .ok_or_else(Error::empty);
            }
            let index = items
                .iter()
                .position(|e| e.id == self.id)
                .ok_or_else(unavailable)?;
            match d {
                NavigateDirection_Parent => Ok(0),
                NavigateDirection_NextSibling => {
                    items.get(index + 1).map(|e| e.id).ok_or_else(Error::empty)
                }
                NavigateDirection_PreviousSibling => index
                    .checked_sub(1)
                    .and_then(|i| items.get(i))
                    .map(|e| e.id)
                    .ok_or_else(Error::empty),
                _ => Err(Error::empty()),
            }
        })?;
        Ok(self.fragment(id))
    }

    fn runtime_id(&self) -> WinResult<*mut SAFEARRAY> {
        if self.id == 0 {
            return Ok(null_mut());
        }
        // UIA owns the array after a successful return.
        unsafe {
            let array = SafeArrayCreateVector(VT_I4, 0, 2);
            if array.is_null() {
                return Err(E_OUTOFMEMORY.into());
            }
            for (i, value) in [UiaAppendRuntimeId, self.id].iter().enumerate() {
                if let Err(error) =
                    SafeArrayPutElement(array, &(i as i32), std::ptr::from_ref(value).cast())
                {
                    let _ = SafeArrayDestroy(array);
                    return Err(error);
                }
            }
            Ok(array)
        }
    }
    fn bounds(&self) -> WinResult<UiaRect> {
        let hwnd = self.tree.hwnd();
        if self.id == 0 {
            self.tree.read(|_| Ok(()))?;
            let mut r = RECT::default();
            unsafe {
                GetWindowRect(hwnd, &mut r)?;
            }
            return Ok(UiaRect {
                left: r.left.into(),
                top: r.top.into(),
                width: (r.right - r.left).into(),
                height: (r.bottom - r.top).into(),
            });
        }
        let (scale, r) = self.tree.read(|frame| {
            let row = frame
                .items
                .iter()
                .find(|e| e.id == self.id)
                .ok_or_else(unavailable)?;
            Ok((frame.scale, row.item.area))
        })?;
        if r.w <= 0. || r.h <= 0. {
            return Ok(UiaRect::default());
        }
        let mut origin = POINT::default();
        unsafe {
            ClientToScreen(hwnd, &mut origin).ok()?;
        }
        Ok(UiaRect {
            left: f64::from(origin.x) + f64::from(r.x * scale),
            top: f64::from(origin.y) + f64::from(r.y * scale),
            width: f64::from(r.w * scale),
            height: f64::from(r.h * scale),
        })
    }
    fn post(&self, invoke: bool) -> WinResult<()> {
        let item = self.tree.item(self.id)?;
        let hwnd = self.tree.hwnd();
        if !item.enabled
            || !item.focusable()
            || (invoke && !item.invokes())
            || !unsafe { IsWindowEnabled(hwnd) }.as_bool()
        {
            return Err(disabled());
        }
        unsafe {
            PostMessageW(
                Some(hwnd),
                ACTION,
                WPARAM(self.id as usize),
                LPARAM(invoke as isize),
            )
        }
    }
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot
)]
struct Root(Provider);
#[implement(IRawElementProviderSimple, IRawElementProviderFragment)]
struct ChildProvider(Provider);
#[implement(IInvokeProvider)]
struct InvokeProvider(Provider);

impl IInvokeProvider_Impl for InvokeProvider_Impl {
    fn Invoke(&self) -> WinResult<()> {
        self.0.post(true)
    }
}

// windows-rs maps Error::empty() to S_OK and a null interface pointer.
// UIA uses that combination for absent patterns, hosts and siblings.
macro_rules! fragment {
    ($ty:ty) => {
        impl IRawElementProviderSimple_Impl for $ty {
            fn ProviderOptions(&self) -> WinResult<ProviderOptions> {
                Ok(ProviderOptions_ServerSideProvider)
            }
            fn GetPatternProvider(&self, id: UIA_PATTERN_ID) -> WinResult<IUnknown> {
                if self.0.id != 0
                    && id == UIA_InvokePatternId
                    && self.0.tree.item(self.0.id)?.invokes()
                {
                    let pattern: IInvokeProvider = InvokeProvider(self.0.clone()).into();
                    return pattern.cast();
                }
                Err(Error::empty())
            }
            fn GetPropertyValue(&self, prop: UIA_PROPERTY_ID) -> WinResult<VARIANT> {
                self.0.property(prop)
            }
            fn HostRawElementProvider(&self) -> WinResult<IRawElementProviderSimple> {
                if self.0.id == 0 {
                    self.0.tree.read(|_| Ok(()))?;
                    return unsafe { UiaHostProviderFromHwnd(self.0.tree.hwnd()) };
                }
                Err(Error::empty())
            }
        }
        impl IRawElementProviderFragment_Impl for $ty {
            fn Navigate(&self, d: NavigateDirection) -> WinResult<IRawElementProviderFragment> {
                self.0.navigate(d)
            }
            fn GetRuntimeId(&self) -> WinResult<*mut SAFEARRAY> {
                self.0.runtime_id()
            }
            fn BoundingRectangle(&self) -> WinResult<UiaRect> {
                self.0.bounds()
            }
            fn GetEmbeddedFragmentRoots(&self) -> WinResult<*mut SAFEARRAY> {
                Ok(null_mut())
            }
            fn SetFocus(&self) -> WinResult<()> {
                if self.0.id == 0 {
                    return self.0.tree.read(|_| Ok(()));
                }
                self.0.post(false)
            }
            fn FragmentRoot(&self) -> WinResult<IRawElementProviderFragmentRoot> {
                self.0.tree.read(|_| Ok(()))?;
                Ok(Root(Provider::new(&self.0.tree, 0)).into())
            }
        }
    };
}
fragment!(Root_Impl);
fragment!(ChildProvider_Impl);

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> WinResult<IRawElementProviderFragment> {
        let mut origin = POINT::default();
        unsafe {
            ClientToScreen(self.0.tree.hwnd(), &mut origin).ok()?;
        }
        let id = self.0.tree.read(|frame| {
            let x = (x - origin.x as f64) as f32 / frame.scale;
            let y = (y - origin.y as f64) as f32 / frame.scale;
            Ok(frame
                .items
                .iter()
                .rev()
                .find(|e| e.item.area.contains(x, y))
                .map_or(0, |e| e.id))
        })?;
        Ok(self.0.fragment(id))
    }
    fn GetFocus(&self) -> WinResult<IRawElementProviderFragment> {
        if unsafe { GetFocus() } != self.0.tree.hwnd() {
            return Err(Error::empty());
        }
        let id = self.0.tree.read(|frame| {
            Ok(frame
                .items
                .iter()
                .find(|e| e.item.focused)
                .map_or(0, |e| e.id))
        })?;
        Ok(self.0.fragment(id))
    }
}
