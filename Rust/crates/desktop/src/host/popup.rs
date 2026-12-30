//! A list is an owned top-level window, as in CenteredDropDown. Input stays
//! captured by its owner, so no nested message loop or duplicate editor state.
use super::*;
use crate::paint::rect;

pub(super) struct Popup {
    hwnd: HWND,
    owner: HWND,
    canvas: Option<Canvas>,
    bounds: RECT,
}

#[cfg(test)]
impl Popup {
    pub(super) fn test_geometry(&self) -> (HWND, RECT, f32) {
        (self.hwnd, self.bounds, self.canvas.as_ref().unwrap().scale)
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        self.canvas.take();
        unsafe {
            if GetCapture() == self.owner {
                let _ = ReleaseCapture();
            }
            if GetWindow(self.hwnd, GW_OWNER).ok() == Some(self.owner) {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn place(anchor: RECT, work: RECT, height: i32, gap: i32) -> RECT {
    let width = (anchor.right - anchor.left).clamp(1, (work.right - work.left).max(1));
    let height = height.clamp(1, (work.bottom - work.top).max(1));
    let x = anchor.left.clamp(work.left, work.right - width);
    let below = anchor.bottom + gap;
    let above = anchor.top - height - gap;
    let y = if below + height <= work.bottom
        || (above < work.top && work.bottom - below >= anchor.top - gap - work.top)
    {
        below
    } else {
        above
    }
    .clamp(work.top, work.bottom - height);
    RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    }
}

impl Host {
    pub(super) fn draw_list(&mut self, owner: HWND, scale: f32) -> WinResult<()> {
        let Some((anchor, height)) = self.ui.dropdown_anchor() else {
            self.popup = None;
            return Ok(());
        };
        unsafe {
            let mut origin = POINT::default();
            ClientToScreen(owner, &mut origin).ok()?;
            let px = |v: f32| (v * scale).round() as i32;
            let button = RECT {
                left: origin.x + px(anchor.x),
                right: origin.x + px(anchor.right()),
                top: origin.y + px(anchor.y),
                bottom: origin.y + px(anchor.bottom()),
            };
            let monitor = MonitorFromRect(&button, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(monitor, &mut info).ok()?;
            let bounds = place(button, info.rcWork, px(height), px(4.));
            let (x, y, w, h) = (
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
            );
            if self.popup.is_none() {
                let hwnd = CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
                    SECONDARY,
                    w!(""),
                    WS_POPUP,
                    x,
                    y,
                    w,
                    h,
                    Some(owner),
                    None,
                    Some(HINSTANCE(GetModuleHandleW(None)?.0)),
                    None,
                )?;
                self.popup = Some(Popup {
                    hwnd,
                    owner,
                    canvas: None,
                    bounds: RECT::default(),
                });
            }
            let list = self.popup.as_mut().unwrap();
            if list.bounds != bounds {
                SetWindowPos(list.hwnd, None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER)?;
                let radius = px(16.);
                let mask = CreateRoundRectRgn(0, 0, w + 1, h + 1, radius, radius);
                if SetWindowRgn(list.hwnd, Some(mask), false) == 0 {
                    let _ = DeleteObject(mask.into());
                }
                list.bounds = bounds;
            }
            if let Some(canvas) = &mut list.canvas {
                canvas.resize(w as u32, h as u32, scale)?;
            } else {
                list.canvas = Some(Canvas::window(
                    list.hwnd,
                    w as u32,
                    h as u32,
                    scale,
                    Path::new(""),
                )?);
            }
            let canvas = list.canvas.as_ref().unwrap();
            let area = rect(
                (x - origin.x) as f32 / scale,
                (y - origin.y) as f32 / scale,
                w as f32 / scale,
                h as f32 / scale,
            );
            self.ui.dropdown(canvas, area);
            canvas.end()?;
            if IsWindowVisible(owner).as_bool() && !IsIconic(owner).as_bool() {
                if !IsWindowVisible(list.hwnd).as_bool() {
                    let _ = ShowWindow(list.hwnd, SW_SHOWNOACTIVATE);
                }
                if GetCapture() != owner {
                    SetCapture(owner);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn placement_uses_monitor_work_area_including_negative_coordinates() {
        let work = RECT {
            left: -1920,
            right: 0,
            top: -50,
            bottom: 1030,
        };
        let mut button = RECT {
            left: -960,
            right: -600,
            top: 550,
            bottom: 594,
        };
        let below = place(button, work, 280, 4);
        assert_eq!((below.left, below.top, below.bottom), (-960, 598, 878));
        button.top = 850;
        button.bottom = 894;
        let above = place(button, work, 280, 4);
        assert_eq!((above.top, above.bottom), (566, 846));
        button.left = -300;
        button.right = 60;
        let clipped = place(button, work, 280, 4);
        assert_eq!((clipped.left, clipped.right), (-360, 0));
    }
}
