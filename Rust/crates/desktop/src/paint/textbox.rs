//! Text ranges in the editor are UTF-8 byte ranges. DirectWrite uses UTF-16
//! code units. Never let a layout hit split a surrogate pair or index stale text.
use super::*;
use std::ops::Range;
use windows::core::BOOL;

pub(crate) struct Textbox {
    layout: IDWriteTextLayout,
    text: String,
    origin: Vector2,
}
impl Textbox {
    pub fn new(c: &Canvas, area: Rect, text: &str, align: Align) -> Result<Self> {
        let h = if align == Align::Wrap {
            100000.
        } else {
            area.h
        };
        let layout = c.fonts.layout(text, Font::Body, align, area.w, h)?;
        Ok(Self {
            layout,
            text: text.into(),
            origin: Vector2 {
                X: area.x,
                Y: area.y,
            },
        })
    }
    fn offset(&self, index: usize) -> u32 {
        self.text
            .get(..index)
            .unwrap_or(&self.text)
            .encode_utf16()
            .count() as u32
    }
    pub fn point(&self, index: usize) -> Rect {
        let mut hit = DWRITE_HIT_TEST_METRICS::default();
        let (mut x, mut y) = (0., 0.);
        unsafe {
            let _ = self.layout.HitTestTextPosition(
                self.offset(index),
                false,
                &mut x,
                &mut y,
                &mut hit,
            );
        }
        rect(
            self.origin.X + x,
            self.origin.Y + y,
            1.,
            hit.height.max(16.),
        )
    }
    pub fn hit(&self, current: &str, x: f32, y: f32) -> Option<usize> {
        if current != self.text {
            return None;
        }
        let mut hit = DWRITE_HIT_TEST_METRICS::default();
        let (mut after, mut inside) = (BOOL::default(), BOOL::default());
        unsafe {
            self.layout
                .HitTestPoint(
                    x - self.origin.X,
                    y - self.origin.Y,
                    &mut after,
                    &mut inside,
                    &mut hit,
                )
                .ok()?;
        }
        let position = hit.textPosition + if after.as_bool() { hit.length } else { 0 };
        let mut units = 0;
        for (index, ch) in current.char_indices() {
            if units >= position {
                return Some(index);
            }
            units += ch.len_utf16() as u32;
        }
        Some(current.len())
    }
    pub fn navigate(&self, text: &str, index: usize, vk: u32) -> Option<usize> {
        let caret = self.point(index);
        let (x, y) = match vk {
            35 => (1e5, caret.y + 8.),
            36 => (-1e5, caret.y + 8.),
            38 => (caret.x, caret.y - 8.),
            40 => (caret.x, caret.bottom() + 8.),
            _ => return None,
        };
        self.hit(text, x, y)
    }
    pub fn scroll(&mut self, viewport: Rect, caret: Option<usize>, offset: f32, max: f32) -> f32 {
        let offset = if let Some(caret) = caret {
            let caret = self.point(caret);
            offset
                .min(caret.y - viewport.y)
                .max(caret.bottom() - viewport.bottom())
                .clamp(0., max)
        } else {
            offset.min(max)
        };
        self.origin.Y -= offset;
        offset
    }
    pub fn paint(
        &mut self,
        c: &Canvas,
        viewport: Rect,
        selection: Range<usize>,
        caret: usize,
        blink: bool,
        fg: Color,
    ) {
        let caret = self.point(caret);
        let dx = (caret.right() - viewport.right()).max(0.);
        self.origin.X -= dx;
        unsafe {
            if !selection.is_empty() {
                let start = self.offset(selection.start);
                let length = self.offset(selection.end).saturating_sub(start);
                let mut count = 0;
                let _ = self.layout.HitTestTextRange(
                    start,
                    length,
                    self.origin.X,
                    self.origin.Y,
                    None,
                    &mut count,
                );
                let mut ranges = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
                if self
                    .layout
                    .HitTestTextRange(
                        start,
                        length,
                        self.origin.X,
                        self.origin.Y,
                        Some(&mut ranges),
                        &mut count,
                    )
                    .is_ok()
                {
                    for area in ranges {
                        c.fill(
                            rect(area.left, area.top, area.width, area.height),
                            0.,
                            0x865895bd,
                        );
                    }
                }
            }
            c.brush.SetColor(&rgba(fg));
            c.target.DrawTextLayout(
                self.origin,
                &self.layout,
                &c.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
            if blink && selection.is_empty() {
                c.fill(rect(caret.x - dx, caret.y, 1., caret.h), 0., TEXT);
            }
        }
    }
}
