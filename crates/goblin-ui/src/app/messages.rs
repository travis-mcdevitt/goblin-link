//! Selection stays in the transcript. Only the action menu takes input away from chat.
use super::*;
use crate::data::{AgentKind, Turn};
use goblin_ui_kit::widgets::TurnStatus;

const QUOTE_BYTES: usize = 512;

#[derive(PartialEq)]
struct Recipient {
    profile: String,
    agent: AgentKind,
    epoch: u64,
    chat: String,
}

impl Recipient {
    fn current(data: &dyn DataProvider) -> Option<Self> {
        let (profile, agent, epoch) = data.message_owner()?;
        Some(Self {
            profile: profile.into(),
            agent,
            epoch,
            chat: data.active_chat().into(),
        })
    }
    fn matches(&self, data: &dyn DataProvider) -> bool {
        self.chat == data.active_chat()
            && data.message_owner() == Some((&self.profile, self.agent, self.epoch))
    }
}

struct Selection {
    index: usize,
    id: Option<String>,
    recipient: Option<Recipient>,
    shown: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    Reply,
    Resend,
    ResendUncertain,
}

struct Menu {
    action: Action,
    source: u64,
    drawn: bool,
}

#[derive(Default)]
pub(super) struct Browser {
    // In transcript coordinates, including bubbles skipped by the sprite cache.
    spans: Vec<Option<(f32, f32)>>,
    top: f32,
    bottom: f32,
    selected: Option<Selection>,
    menu: Option<Menu>,
    draft: Option<Recipient>,
    original: String,
    pub attaching: bool,
    pub audio: Option<String>,
    guard_until: u64,
}

impl Browser {
    pub fn clear_draft(&mut self) {
        self.draft = None;
        self.original.clear();
    }
    pub fn has_draft(&self) -> bool {
        self.draft.is_some()
    }
    pub fn focused(&self) -> Option<usize> {
        self.selected.as_ref().map(|s| s.index)
    }
    pub fn begin(&mut self, count: usize, top: f32, bottom: f32) {
        self.spans.clear();
        self.spans.resize(count, None);
        self.top = top;
        self.bottom = bottom.max(top + 1.);
        if let Some(sel) = &mut self.selected {
            sel.shown = None;
        }
    }
    pub fn record(&mut self, index: usize, turn: &Turn, y: f32, h: f32, scroll: f32) {
        if turn.body.trim().is_empty() {
            return;
        }
        if let Some(slot) = self.spans.get_mut(index) {
            *slot = Some((y + scroll, y + scroll + h));
        }
        if let Some(sel) = self.selected.as_mut().filter(|s| s.index == index) {
            if y < self.bottom && y + h > self.top {
                sel.shown = Some(screens::turn_key(turn, 0));
            }
        }
    }
    fn span(&self, i: usize) -> Option<(f32, f32)> {
        self.spans.get(i).copied().flatten()
    }
    fn last_visible(&self, scroll: f32) -> Option<usize> {
        self.spans.iter().rposition(|span| {
            span.is_some_and(|(a, b)| a < self.bottom + scroll && b > self.top + scroll)
        })
    }
    pub fn guarded(&self, ev: InputEvent, now: u64) -> bool {
        now < self.guard_until && (ev.pressed(Button::A) || ev.pressed(Button::Start))
    }
}

// The on-screen keyboard shows one line. Keep an excerpt visibly quoted,
// including when the source contains line breaks or quotation marks.
fn quote(text: &str) -> String {
    let mut out = String::from("“");
    let mut space = false;
    for c in text.trim().chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if c.is_control() {
            continue;
        }
        if out.len() + usize::from(space) + c.len_utf8() + "…” ".len() > QUOTE_BYTES {
            out.push('…');
            break;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(match c {
            '“' | '”' => '"',
            _ => c,
        });
    }
    out.push_str("”\n");
    out
}

fn busy(turn: &Turn) -> bool {
    matches!(
        turn.status,
        TurnStatus::Sending | TurnStatus::Replying | TurnStatus::Working
    )
}

impl App {
    pub(super) fn close_messages(&mut self) {
        self.messages.selected = None;
        self.messages.menu = None;
        if matches!(self.overlay, Overlay::Messages) {
            self.overlay = Overlay::None;
        }
    }

    // Up walks bubbles. L2/R2 keep the page-sized step, including when the
    // same tall bubble spans several pages. Short chats still move by one.
    pub(super) fn move_message(&mut self, up: bool, page: bool) -> bool {
        if self.active() != Screen::Chat
            || self.talk_button.is_some()
            || self.data.call().is_some()
            || self.waiting_request().is_some()
            || self.request_just_left()
            || self.keyboard_open
        {
            return false;
        }
        let key = Screen::Chat.key();
        let max = self.content_h_of(key);
        let old = self.scroll_of(key).min(max);
        let height = self.messages.bottom - self.messages.top;
        let mut target = if page {
            (old + (if up { -0.8 } else { 0.8 }) * height).clamp(0., max)
        } else {
            old
        };
        let turns = self.data.main_chat();
        let current = self.messages.focused();
        let mut next = self.messages.last_visible(target);
        if let Some(i) = current {
            let Some((a, b)) = self.messages.span(i) else {
                return false;
            };
            let inside = if up {
                a < old + self.messages.top - 1.
            } else {
                b > old + self.messages.bottom + 1.
            };
            if inside && (!page || next == Some(i)) {
                let step = if page {
                    height * 0.8
                } else {
                    self.theme.metrics.row * 2.
                };
                target = if up {
                    (old - step).max(a - self.messages.top)
                } else {
                    (old + step).min(b - self.messages.bottom)
                };
                next = Some(i);
            } else if !page
                || (target - old).abs() < 1.
                || next.is_none()
                || next.is_some_and(|n| if up { n >= i } else { n <= i })
            {
                let eligible = |t: &Turn| !t.body.trim().is_empty();
                next = if up {
                    turns
                        .get(..i)
                        .and_then(|prior| prior.iter().rposition(eligible))
                } else {
                    turns
                        .iter()
                        .enumerate()
                        .skip(i + 1)
                        .find(|(_, t)| eligible(t))
                        .map(|(i, _)| i)
                };
                if next.is_none() {
                    if up {
                        self.want_older = true;
                    } else {
                        self.close_messages();
                        self.autoscroll_bottom(key);
                    }
                    return true;
                }
                target = old;
            }
        }
        let Some(index) = next.filter(|&i| i < turns.len()) else {
            return false;
        };
        if let Some((a, b)) = self.messages.span(index) {
            if b - a <= height {
                target = target
                    .min(a - self.messages.top)
                    .max(b - self.messages.bottom);
            } else if current != Some(index) && !page {
                target = if up {
                    b - self.messages.bottom
                } else {
                    a - self.messages.top
                };
            }
        }
        self.messages.selected = Some(Selection {
            index,
            id: self.data.message_id(index).map(str::to_owned),
            recipient: Recipient::current(&*self.data),
            shown: None,
        });
        self.pin_bottom = None;
        self.focus_settling = false;
        self.set_scroll(key, target.clamp(0., max));
        true
    }

    pub(super) fn check_messages(&mut self) -> bool {
        let mut changed = false;
        if let Some(sel) = &self.messages.selected {
            let data = &*self.data;
            let index = match sel.id.as_deref() {
                Some(id) if data.message_id(sel.index) != Some(id) => {
                    (0..data.main_chat().len()).find(|&i| data.message_id(i) == Some(id))
                }
                _ => Some(sel.index),
            };
            let turn = index.and_then(|i| data.main_chat().get(i));
            let stale = self
                .messages
                .menu
                .as_ref()
                .is_some_and(|m| turn.map(|t| screens::turn_key(t, 0)) != Some(m.source));
            if stale
                || sel.recipient != Recipient::current(data)
                || data.call().is_some()
                || self.waiting_request().is_some()
                || self.active() != Screen::Chat
                || turn.is_none()
            {
                self.close_messages();
                self.messages.guard_until = self.now_ms.saturating_add(400);
                changed = true;
            } else if let (Some(sel), Some(i)) = (&mut self.messages.selected, index) {
                sel.index = i;
            }
        }
        if self.messages.attaching
            && (self
                .messages
                .draft
                .as_ref()
                .map_or(true, |d| !d.matches(&*self.data))
                || self.waiting_request().is_some()
                || self.data.call().is_some())
        {
            self.cancel_attachment();
            changed = true;
        }
        if let Some(d) = &self.messages.draft {
            // A status refresh must not silently change R1 back to voice notes.
            if d.chat != self.data.active_chat()
                || self.data.message_draft_owner() != Some((&d.profile, d.agent, d.epoch))
            {
                self.clear_reply();
                if let Some((_, saved)) = &mut self.renaming {
                    saved.clear();
                } else {
                    self.composer.clear();
                    self.keyboard_open = false;
                }
                changed = true;
            } else if self.keyboard_open
                && self.renaming.is_none()
                && self.waiting_request().is_some()
            {
                self.keyboard_open = false;
                changed = true;
            }
        }
        changed
    }

    fn message_action(&self) -> Option<Action> {
        let sel = self.messages.selected.as_ref()?;
        let turn = self.data.main_chat().get(sel.index)?;
        if !sel.recipient.as_ref()?.matches(&*self.data)
            || sel.shown != Some(screens::turn_key(turn, 0))
            || busy(turn)
            || turn.body.trim().is_empty()
            || self.waiting_request().is_some()
            || self.request_just_left()
            || self.data.call().is_some()
        {
            return None;
        }
        if turn.from_user && matches!(turn.status, TurnStatus::Failed | TurnStatus::Unconfirmed) {
            if !turn.media.is_empty() || !self.data.resendable(sel.index) {
                return None;
            }
            return Some(if turn.status == TurnStatus::Unconfirmed {
                Action::ResendUncertain
            } else {
                Action::Resend
            });
        }
        Some(Action::Reply)
    }

    pub(super) fn handle_history(&mut self, ev: InputEvent) -> bool {
        if self.messages.selected.is_none() {
            return false;
        }
        if self.check_messages() {
            return true;
        }
        // Start confirms only a menu the owner has actually seen. In particular
        // it must not send an unrelated draft while browsing a failure.
        if ev.just_pressed(Button::Start) {
            return true;
        }
        if ev.just_pressed(Button::A) {
            if let Some(action) = self.message_action() {
                if action == Action::Reply && !self.composer.is_empty() {
                    self.show_toast(ToastKind::Info, "Draft in progress", "");
                } else if let Some(source) = self.messages.selected.as_ref().and_then(|s| s.shown) {
                    self.messages.menu = Some(Menu {
                        action,
                        source,
                        drawn: false,
                    });
                    self.overlay = Overlay::Messages;
                }
            }
            return true;
        }
        if ev.pressed(Button::Up)
            || ev.pressed(Button::Down)
            || ev.pressed(Button::L2)
            || ev.pressed(Button::R2)
        {
            self.move_message(
                matches!(ev.button, Button::Up | Button::L2),
                matches!(ev.button, Button::L2 | Button::R2),
            );
            return true;
        }
        if ev.just_pressed(Button::B) {
            self.close_messages();
            self.autoscroll_bottom(Screen::Chat.key());
            return true;
        }
        if matches!(ev.phase, Phase::Press) && ev.button != Button::Select {
            self.close_messages();
        }
        false
    }

    pub(super) fn handle_messages(&mut self, ev: InputEvent, ui: &mut Ui) {
        if ev.just_pressed(Button::B) {
            self.messages.menu = None;
            self.overlay = Overlay::None;
            return;
        }
        if self.check_messages() {
            return;
        }
        let Some(menu) = &self.messages.menu else {
            return;
        };
        let action = menu.action;
        let key = if action == Action::Reply {
            Button::A
        } else {
            Button::Start
        };
        if !menu.drawn || !ev.just_pressed(key) || self.message_action() != Some(action) {
            return;
        }
        let Some(sel) = &self.messages.selected else {
            return;
        };
        let Some(turn) = self.data.main_chat().get(sel.index) else {
            return;
        };
        if action == Action::Reply {
            if !self.composer.is_empty() {
                return;
            }
            self.messages.draft = Recipient::current(&*self.data);
            self.composer = quote(&turn.body);
            self.messages.original.clone_from(&self.composer);
            self.focus_request = Some(1);
            self.keyboard_open = false;
        } else {
            // Explicit new plain text, never an answer or a modification of the original.
            let text = turn.body.clone();
            match self.data.send_user(&text, None) {
                Ok(()) => {
                    ui.mascot.set_state(goblin_ui_kit::MascotState::Thinking);
                    self.autoscroll_bottom(Screen::Chat.key());
                }
                Err(e) => self.show_toast(ToastKind::Error, "Not sent", &e),
            }
        }
        self.close_messages();
        self.messages.guard_until = self.now_ms.saturating_add(400);
    }

    pub(super) fn remove_audio(&mut self) {
        if let Some(id) = self.messages.audio.take() {
            self.data.discard_attachment(id);
        }
    }

    pub(super) fn clear_reply(&mut self) {
        self.remove_audio();
        self.messages.clear_draft();
    }

    pub(super) fn can_send_message_draft(&mut self) -> bool {
        let Some(d) = &self.messages.draft else {
            return true;
        };
        if !d.matches(&*self.data) {
            self.check_messages();
            return false;
        }
        if self.messages.attaching
            || (self.messages.audio.is_none()
                && self
                    .messages
                    .original
                    .trim()
                    .starts_with(self.composer.trim()))
        {
            return false;
        }
        self.waiting_request().is_none() && !self.request_just_left() && self.data.call().is_none()
    }

    pub(super) fn cancel_attachment(&mut self) {
        self.messages.attaching = false;
        if self.talk_button.take().is_some() {
            let _ = self.data.ptt_stop(true);
        }
        if matches!(self.overlay, Overlay::Voice { .. }) {
            self.overlay = Overlay::None;
        }
    }

    pub(super) fn poll_attachment(&mut self) -> bool {
        let Some(result) = self.data.take_attachment() else {
            return false;
        };
        if !std::mem::take(&mut self.messages.attaching) || !self.messages.has_draft() {
            if let Ok(note) = result {
                self.data.discard_attachment(note);
            }
            return false;
        }
        match result {
            Ok(note) => {
                self.messages.audio = Some(note);
                self.messages.guard_until = self.now_ms.saturating_add(400);
            }
            Err(()) => self.show_toast(ToastKind::Error, "Recording failed", "Draft kept"),
        }
        true
    }

    pub(super) fn draw_message_menu(&mut self, p: &mut Painter, bounds: Rect) {
        let action = self.message_action();
        let Some(menu) = &mut self.messages.menu else {
            return;
        };
        menu.drawn = action == Some(menu.action);
        if !menu.drawn {
            return;
        }
        let (title, key, label) = match menu.action {
            Action::Reply => ("Message", Button::A, "Reply"),
            Action::Resend => ("Not sent", Button::Start, "Resend"),
            Action::ResendUncertain => ("May arrive twice", Button::Start, "Resend"),
        };
        let m = p.m();
        let pad = m.pad;
        let w = (m.body * 13.).min(bounds.w - 2. * pad);
        let card = bounds.centered(w, m.row * 3. + pad * 1.5);
        p.scrim(bounds);
        p.canvas
            .fill_rrect(card, m.radius_card, p.theme.pal.surface);
        p.line_centered(
            title,
            TextRole::BodyStrong,
            Rect::new(card.x, card.y + pad, w, m.row),
            p.theme.pal.text,
        );
        for (index, (button, name)) in [(key, label), (Button::B, "Back")].into_iter().enumerate() {
            let cy = card.y + pad + (index as f32 + 1.5) * m.row;
            let x = card.x + pad;
            let kw = p.keycap(button, x, cy, m.row * 0.55);
            p.line(
                name,
                TextRole::Body,
                x + kw + pad * 0.6,
                cy - m.body * 0.65,
                w - kw - pad * 2.6,
                p.theme.pal.text,
            );
        }
    }
}

#[cfg(test)]
mod tests;
