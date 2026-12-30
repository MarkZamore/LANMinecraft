use super::*;
use crate::Message;
use crate::model::Dialog;
use std::sync::mpsc::channel;

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Role {
    Main,
    Dialog(HWND),
    Toast,
}

pub(super) struct Child {
    handle: HWND,
    host: Box<RefCell<Host>>,
    role: Role,
}
impl Drop for Child {
    fn drop(&mut self) {
        unsafe {
            if GetWindowLongPtrW(self.handle, GWLP_USERDATA) == self.address() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}
impl Child {
    fn address(&self) -> isize {
        self.host.as_ref() as *const RefCell<Host> as isize
    }
    fn create(parent: HWND, owner: &Host, msg: Message) -> WinResult<Self> {
        let toast = msg.toast;
        let title = match msg.dialog() {
            Dialog::Notice => w!("LANMinecraft"),
            Dialog::ReceiveWorld => w!("Приём мира"),
            Dialog::ReceivePack => w!("Приём сборки"),
            Dialog::Preset => w!("Пресет управления"),
            Dialog::RemovePack => w!("Удаление сборки"),
            Dialog::RemoveWorld => w!("Удаление мира"),
            Dialog::ConfirmBatch => w!("Подтверждение удаления"),
        };
        let model = Model {
            message: Some(msg),
            background: if toast {
                PathBuf::new()
            } else {
                owner.ui.model.background.clone()
            },
            ..Default::default()
        };
        let role = if toast {
            Role::Toast
        } else {
            Role::Dialog(parent)
        };
        let mut ui = Ui::new(model, owner.ui.tx.clone());
        ui.motion = owner.ui.motion;
        ui.accent = owner.ui.accent;
        let mut state = Host {
            background: None,
            popup: None,
            accessibility: None,
            ui,
            role,
            rx: channel().1,
            canvas: None,
            error: None,
            surrogate: None,
            fast: toast,
            ready: false,
            children: vec![],
        };
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let monitor = MonitorFromWindow(
                if toast { GetForegroundWindow() } else { parent },
                MONITOR_DEFAULTTONEAREST,
            );
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(monitor, &mut info);
            let work = info.rcWork;
            let mut dpi = GetDpiForWindow(parent);
            let mut dy = dpi;
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
            let scale = dpi.max(96) as f32 / 96.;
            let width = if toast {
                320.
            } else {
                568f32.min(((work.right - work.left) as f32 / scale - 24.).max(1.))
            };
            let height = if toast {
                88.
            } else {
                owner
                    .canvas
                    .as_ref()
                    .map_or(250., |c| state.ui.dialog_height(c, width))
            };
            let style = if toast {
                WS_POPUP
            } else {
                WS_POPUP | WS_CAPTION | WS_SYSMENU
            };
            let ex = if toast {
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TRANSPARENT
                    | WS_EX_LAYERED
            } else {
                WS_EX_DLGMODALFRAME
            };
            let mut frame = RECT {
                right: (width * scale).ceil() as i32,
                bottom: (height * scale).ceil() as i32,
                ..Default::default()
            };
            AdjustWindowRectExForDpi(&mut frame, style, false, ex, dpi)?;
            let w = (frame.right - frame.left).min(work.right - work.left);
            let h = (frame.bottom - frame.top).min(work.bottom - work.top);
            let mut base = RECT::default();
            GetWindowRect(parent, &mut base)?;
            let x = if toast {
                work.left + (24. * scale) as i32
            } else {
                ((base.left + base.right - w) / 2).clamp(work.left, work.right - w)
            };
            let y = if toast {
                work.bottom - h - (24. * scale) as i32
            } else {
                ((base.top + base.bottom - h) / 2).clamp(work.top, work.bottom - h)
            };
            let hwnd = CreateWindowExW(
                ex,
                SECONDARY,
                title,
                style,
                x,
                y,
                w,
                h,
                if toast { None } else { Some(parent) },
                None,
                Some(instance),
                None,
            )?;
            if toast {
                let radius = (16. * scale) as i32;
                let mask = CreateRoundRectRgn(0, 0, w + 1, h + 1, radius, radius);
                if SetWindowRgn(hwnd, Some(mask), false) == 0 {
                    let _ = DeleteObject(mask.into());
                }
                let alpha = if state.ui.motion { 0 } else { 255 };
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
            } else {
                theme(hwnd);
            }
            state.fast = toast;
            let child = Self {
                handle: hwnd,
                host: Box::new(RefCell::new(state)),
                role,
            };
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, child.address());
            SetTimer(Some(hwnd), 1, if toast { 16 } else { 100 }, None);
            if !toast {
                let _ = EnableWindow(parent, false);
            }
            #[cfg(not(test))]
            let _ = ShowWindow(
                hwnd,
                if toast {
                    SW_SHOWNOACTIVATE
                } else {
                    SW_SHOWNORMAL
                },
            );
            Ok(child)
        }
    }
    fn position(&self, index: i32) {
        unsafe {
            let foreground = GetForegroundWindow();
            let monitor = MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return;
            }
            let scale = GetDpiForWindow(self.handle).max(96) as f32 / 96.;
            let Ok(state) = self.host.try_borrow() else {
                return;
            };
            let rise = state.ui.toast_phase().1;
            drop(state);
            let x = info.rcWork.left + (24. * scale) as i32;
            let y = info.rcWork.bottom - ((112. + 96. * index as f32 - rise) * scale) as i32;
            let _ = SetWindowPos(
                self.handle,
                Some(HWND_TOPMOST),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

#[cfg(test)]
mod tests;
impl Host {
    pub(super) fn sync_children(&mut self, parent: HWND) {
        self.children.retain(|child| unsafe {
            IsWindow(Some(child.handle)).as_bool()
                && GetWindowLongPtrW(child.handle, GWLP_USERDATA) == child.address()
        });
        if !self
            .children
            .iter()
            .any(|c| matches!(c.role, Role::Dialog(_)))
            && let Some(msg) = self.ui.notice.take()
        {
            self.show_message(parent, msg);
        }
        if let Some(msg) = self.ui.toast.take() {
            if self
                .children
                .iter()
                .filter(|child| child.role == Role::Toast)
                .count()
                >= 3
                && let Some(index) = self
                    .children
                    .iter()
                    .position(|child| child.role == Role::Toast)
            {
                self.children.remove(index);
            }
            self.show_message(parent, msg);
        }
        for (index, child) in self
            .children
            .iter()
            .rev()
            .filter(|child| child.role == Role::Toast)
            .enumerate()
        {
            child.position(index as i32);
        }
    }
    fn show_message(&mut self, parent: HWND, msg: Message) {
        let sequence = msg.sequence;
        let toast = msg.toast;
        match Child::create(parent, self, msg) {
            Ok(child) => self.children.push(child),
            Err(_) if !toast => {
                self.ui.tx.send(Action::Answer {
                    sequence,
                    button: None,
                });
            }
            Err(_) => {}
        }
    }
}
