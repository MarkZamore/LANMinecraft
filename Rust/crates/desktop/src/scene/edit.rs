use super::*;
use std::ops::Range;

#[derive(Default)]
pub(super) struct Editor {
    pub anchor: usize,
    pub caret: usize,
    pub fields: [Option<Textbox>; 3],
    pub bring_into_view: bool,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
}
impl Editor {
    pub fn index(id: &Key) -> usize {
        match id {
            Key::Name => 0,
            Key::Memory => 1,
            _ => 2,
        }
    }
    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    pub fn jump(&mut self, to: usize, extend: bool) {
        self.bring_into_view = true;
        self.caret = to;
        if !extend {
            self.anchor = to;
        }
    }
    pub fn reset(&mut self, len: usize) {
        self.jump(len, false);
        self.undo.clear();
        self.redo.clear();
    }
}
impl Ui {
    pub fn composition_anchor(&self) -> Option<Rect> {
        if !self.editing_text() {
            return None;
        }
        let layout = self.editor.fields[Editor::index(&self.focus)].as_ref()?;
        Some(layout.point(self.editor.caret))
    }
    fn field_value(&self) -> Option<&str> {
        match self.focus {
            Key::Name => Some(&self.name),
            Key::Memory => Some(&self.memory),
            Key::Draft => Some(&self.draft),
            _ => None,
        }
    }
    pub fn selected_text(&self) -> Option<&str> {
        let range = self.editor.range();
        if range.is_empty() {
            None
        } else {
            self.field_value()?.get(range)
        }
    }
    pub(super) fn click_edit(&mut self, x: f32, y: f32, drag: bool) {
        if let Some(text) = self.field_value()
            && let Some(layout) = &self.editor.fields[Editor::index(&self.focus)]
            && let Some(pos) = layout.hit(text, x, y)
        {
            self.editor.jump(pos, drag);
        }
    }
    pub(super) fn reset_edit(&mut self) {
        self.editor.reset(self.field_value().map_or(0, str::len));
    }
    pub fn input(&mut self, text: &str) {
        self.replace(text, None);
    }
    fn replace(&mut self, text: &str, undo: Option<bool>) {
        if !self.editing_text()
            || (self.model.busy || self.model.running) && self.focus != Key::Draft
        {
            return;
        }
        let (field, limit) = match self.focus {
            Key::Name if text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => {
                (&mut self.name, 16)
            }
            Key::Memory if text.bytes().all(|b| b.is_ascii_digit()) => (&mut self.memory, 4000),
            Key::Draft => (&mut self.draft, 4000),
            _ => return,
        };
        let selection = self.editor.range();
        if let Some(undo) = undo {
            let (from, to) = if undo {
                (&mut self.editor.undo, &mut self.editor.redo)
            } else {
                (&mut self.editor.redo, &mut self.editor.undo)
            };
            let Some((previous, pos)) = from.pop() else {
                return;
            };
            to.push((std::mem::replace(field, previous), self.editor.caret));
            self.editor.jump(pos, false);
        } else {
            let Some(previous) = field.get(selection.clone()) else {
                return;
            };
            let kept = field.encode_utf16().count() - previous.encode_utf16().count();
            if kept + text.encode_utf16().count() > limit {
                return;
            }
            if previous != text {
                self.editor.undo.push((field.clone(), self.editor.caret));
                self.editor.redo.clear();
                if self.editor.undo.len() > 100 {
                    self.editor.undo.remove(0);
                }
                let pos = selection.start + text.len();
                field.replace_range(selection, text);
                self.editor.jump(pos, false);
            }
        }
        if self.focus == Key::Memory && !field.is_empty() {
            let limit = self.model.max_memory_gb.max(1);
            let mut n = field.parse::<u32>().unwrap_or(u32::MAX);
            if n > limit {
                n = limit;
                *field = n.to_string();
                self.editor.jump(field.len(), false);
            }
            if n > 0 && self.model.memory_gb != n {
                self.model.memory_gb = n;
                self.send(Action::SetMemory(n));
            }
        }
    }
    pub(super) fn edit_key(&mut self, vk: u32, shift: bool, ctrl: bool) {
        let Some(text) = self.field_value() else {
            return;
        };
        let caret = self.editor.caret;
        if !text.is_char_boundary(caret) {
            self.reset_edit();
            return;
        }
        let selected = self.editor.range();
        let left = || {
            if ctrl {
                let trimmed = text[..caret].trim_end();
                trimmed
                    .rfind(char::is_whitespace)
                    .and_then(|i| trimmed[i..].chars().next().map(|c| i + c.len_utf8()))
                    .unwrap_or(0)
            } else {
                text[..caret]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i)
            }
        };
        let right = || {
            if ctrl {
                let next = text[caret..]
                    .trim_start_matches(|c: char| !c.is_whitespace())
                    .trim_start();
                text.len() - next.len()
            } else {
                caret + text[caret..].chars().next().map_or(0, char::len_utf8)
            }
        };
        match vk {
            65 if ctrl => {
                let len = text.len();
                self.editor.jump(0, false);
                self.editor.jump(len, true);
            }
            90 | 89 if ctrl => self.replace("", Some(vk == 90 && !shift)),
            8 | 46 => {
                if selected.is_empty() {
                    let pos = if vk == 8 { left() } else { right() };
                    self.editor.anchor = pos;
                }
                self.input("");
            }
            37 | 39 => {
                let pos = match (vk, !shift && !selected.is_empty()) {
                    (37, true) => selected.start,
                    (39, true) => selected.end,
                    (37, false) => left(),
                    _ => right(),
                };
                self.editor.jump(pos, shift);
            }
            35 | 36 | 38 | 40 => {
                let layout = self.editor.fields[Editor::index(&self.focus)].as_ref();
                let next = if ctrl {
                    None
                } else {
                    layout.and_then(|l| l.navigate(text, caret, vk))
                };
                let pos = next.unwrap_or(if matches!(vk, 35 | 40) { text.len() } else { 0 });
                self.editor.jump(pos, shift);
            }
            13 if self.focus == Key::Draft => self.input("\n"),
            13 => {
                if self.focus == Key::Name {
                    self.activate(Key::Save);
                }
                self.set_focus(Key::None);
            }
            27 if self.focus == Key::Name => {
                self.name.clone_from(&self.model.name);
                self.editing = self.name.is_empty();
                self.pending_name = false;
                self.set_focus(Key::None);
            }
            _ => {}
        }
    }
}
