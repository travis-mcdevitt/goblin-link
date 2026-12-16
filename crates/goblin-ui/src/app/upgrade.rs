//! The launcher selects the same data directory as the daemon. No profile
//! or pairing files are needed to remember the last update the owner saw.
use super::*;
#[cfg(test)]
use crate::data::AgentKind;
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const TAG: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const MARKER: &str = "last-update";
const LAST_UNMARKED: &str = "v0.1.1";

// Follow this project’s build order: v1.2.3 < v1.2.3-dev.2 < v1.2.4.
fn version(tag: &str) -> Option<[u32; 4]> {
    fn number(s: &str) -> Option<u32> {
        let n = s.parse::<u32>().ok()?;
        (n.to_string() == s).then_some(n)
    }
    let tag = tag.strip_prefix('v')?;
    let (base, dev) = match tag.split_once("-dev.") {
        Some((base, n)) => (base, number(n).filter(|n| *n > 0)?),
        None => (tag, 0),
    };
    let mut parts = base.split('.');
    let result = [
        number(parts.next()?)?,
        number(parts.next()?)?,
        number(parts.next()?)?,
        dev,
    ];
    parts.next().is_none().then_some(result)
}

fn remember(path: &Path, tag: &str) -> io::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| {
        writeln!(file, "{tag}")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn pending(path: &Path, tag: &str, prior_ui: bool) -> io::Result<bool> {
    let Some(current) = version(tag) else {
        return Ok(false);
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    match file {
        Ok(file) => {
            if !file.metadata()?.is_file() {
                return Ok(false);
            }
            let mut value = String::new();
            file.take(65).read_to_string(&mut value)?;
            if value.len() <= 64 {
                if let Some(previous) = version(value.trim_end()) {
                    // Never lower the marker on a rollback.
                    return Ok(current > previous);
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if prior_ui && version(LAST_UNMARKED).is_some_and(|v| current > v) {
                return Ok(true);
            }
        }
        Err(e) => return Err(e),
    }
    remember(path, tag)?;
    Ok(false)
}

pub(super) struct Notice {
    path: PathBuf,
    body: String,
    offset: f32,
    limit: f32,
}

impl App {
    /// Called only by the live NextUI launcher. Use the compiled copy of
    /// the tagged entry, never text edited on the card, for a chat draft.
    pub fn check_upgrade(&mut self, data: &Path, prior_ui: bool) {
        let path = data.join(MARKER);
        if !pending(&path, TAG, prior_ui).unwrap_or(false) {
            return;
        }
        let Ok(pak) =
            serde_json::from_str::<serde_json::Value>(include_str!("../../../../pak.json"))
        else {
            return;
        };
        let Some(body) = pak["changelog"][TAG].as_str() else {
            return;
        };
        if pak["version"] != TAG || body.trim().is_empty() || body.len() > 2048 {
            return;
        }
        self.upgrade = Some(Notice {
            path,
            body: body.trim().to_owned(),
            offset: 0.,
            limit: 0.,
        });
    }

    pub(super) fn offer_upgrade(&mut self) -> bool {
        if self.upgrade.is_none() {
            return false;
        }
        let clear = self.active() == Screen::Chat
            && self.data.active_chat() == MAIN_CHAT
            && self.talk_button.is_none()
            && !self.keyboard_open
            && self.data.call().is_none()
            && self.waiting_request().is_none()
            && !self.request_just_left();
        if matches!(self.overlay, Overlay::Upgrade) && !clear {
            self.overlay = Overlay::None;
            return true;
        }
        if clear && self.welcomed && matches!(self.overlay, Overlay::None) && self.toast.is_none() {
            self.overlay = Overlay::Upgrade;
            return true;
        }
        false
    }

    fn can_ask_muse(&self) -> bool {
        self.composer.is_empty()
            && self.data.active_chat() == MAIN_CHAT
            && self.waiting_request().is_none()
            && self.data.muse_draft_target().is_some()
    }

    // Both Start shortcuts pass here. Also clear the draft before drawing
    // another profile, even if a rename has temporarily borrowed the keyboard.
    pub(super) fn discard_stale_upgrade_draft(&mut self) -> bool {
        let Some((name, epoch)) = &self.upgrade_draft else {
            return false;
        };
        if self.data.muse_draft_target() == Some((name.as_str(), *epoch)) {
            return false;
        }
        self.upgrade_draft = None;
        if let Some((_, saved)) = &mut self.renaming {
            saved.clear();
        } else {
            self.composer.clear();
            self.keyboard_open = false;
        }
        true
    }

    pub(super) fn handle_upgrade(&mut self, ev: InputEvent) {
        let ask = ev.just_pressed(Button::A) && self.can_ask_muse();
        if ask || ev.just_pressed(Button::B) {
            if let Some(notes) = self.upgrade.take() {
                if let Some((name, epoch)) = self.data.muse_draft_target().filter(|_| ask) {
                    self.upgrade_draft = Some((name.to_owned(), epoch));
                    // The keyboard shows the end of one line. Keep the
                    // question visible where the owner can edit it.
                    let changes = notes.body.split_whitespace().collect::<Vec<_>>().join(" ");
                    self.composer = format!(
                        "I updated to Goblin Link {TAG}. {changes} What should I try first?"
                    );
                    self.kb = KeyboardState::default();
                    self.keyboard_open = true;
                }
                if remember(&notes.path, TAG).is_err() {
                    eprintln!("Could not save the update marker");
                }
            }
            self.overlay = Overlay::None;
        } else if let Some(notes) = &mut self.upgrade {
            let step = self.theme.metrics.body * 2.;
            if ev.pressed(Button::Down) {
                notes.offset = (notes.offset + step).min(notes.limit);
            } else if ev.pressed(Button::Up) {
                notes.offset = (notes.offset - step).max(0.);
            }
        }
    }

    pub(super) fn draw_upgrade(&mut self, p: &mut Painter, bounds: Rect) {
        let ask = self.can_ask_muse();
        let Some(notes) = &mut self.upgrade else {
            return;
        };
        let m = p.m();
        let pal = &p.theme.pal;
        let pad = m.pad * 1.5;
        let w = (bounds.w - pad * 2.).min(m.body * 31.);
        let x = bounds.cx() - w / 2.;
        let top = pad + m.title * 1.6;
        let h = (bounds.h - top - m.hintbar - pad).max(1.);
        p.line(
            &format!("What’s new in {TAG}"),
            TextRole::Title,
            x,
            pad,
            w,
            pal.text,
        );
        let area = Rect::new(x, top, w, h);
        let full = p.paragraph_height(&notes.body, TextRole::Body, w);
        notes.limit = (full - h).max(0.);
        notes.offset = notes.offset.min(notes.limit);
        let clip = p.canvas.push_clip(area);
        p.paragraph(
            &notes.body,
            TextRole::Body,
            x,
            top - notes.offset,
            w,
            pal.text,
        );
        p.canvas.set_clip(clip);
        let mut hints = Hints::new();
        if ask {
            hints = hints.add(Button::A, "Ask Muse");
        }
        hints = hints.add(Button::B, "Done");
        if notes.limit > 0. {
            let thumb = (h * h / full).max(m.pad).min(h);
            let y = top + (h - thumb) * notes.offset / notes.limit;
            p.canvas.fill_rrect(
                Rect::new(area.right() + m.pad * 0.4, y, m.hairline * 3., thumb),
                m.hairline,
                pal.accent,
            );
            hints = hints.add(Button::Up, "").add(Button::Down, "Scroll");
        }
        p.hint_bar(
            Rect::new(bounds.x, bounds.bottom() - m.hintbar, bounds.w, m.hintbar),
            &hints,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_legacy_relaunch_rollback_and_numeric_upgrades() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MARKER);
        let first = "v0.1.1-dev.1";
        assert!(!pending(&path, first, false).unwrap());
        assert!(!pending(&path, first, true).unwrap());
        fs::remove_file(&path).unwrap();
        assert!(pending(&path, first, true).unwrap());
        // Quitting without dismissing must not count as a dismissal.
        assert!(pending(&path, first, true).unwrap());
        remember(&path, first).unwrap();
        for tag in ["v0.1.1-dev.2", "v0.1.1-dev.10", "v0.1.2"] {
            assert!(pending(&path, tag, false).unwrap());
            remember(&path, tag).unwrap();
            assert!(!pending(&path, tag, true).unwrap());
            assert!(!pending(&path, first, true).unwrap());
            assert!(!pending(&path, tag, true).unwrap());
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "v0.1.2\n");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn invalid_state_cannot_inject_notes_or_redirect_the_marker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MARKER);
        for invalid in [
            "",
            "v0.1.1-dev.0",
            "v0.1.1.0",
            "v1.2.3\nmessage",
            &"x".repeat(5000),
        ] {
            fs::write(&path, invalid).unwrap();
            assert!(!pending(&path, "v0.1.2", true).unwrap());
        }
        fs::remove_file(&path).unwrap();
        let other = dir.path().join("other");
        fs::write(&other, "v0.1.0").unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        assert!(pending(&path, TAG, true).is_err());
        assert_eq!(fs::read_to_string(other).unwrap(), "v0.1.0");
    }

    fn launch(data: &Path, agent: Option<AgentKind>, draft: &str) -> (App, Ui) {
        let mut mock = MockProvider::new();
        mock.profiles[0].agent = agent;
        mock.profiles[0].paired = agent.is_some();
        let mut app = App::with_provider(Theme::new(Mode::Light, 1.), Box::new(mock));
        let mut ui = Ui::new().unwrap();
        app.composer = draft.into();
        app.check_upgrade(data, true);
        app.tick(&mut ui, 100);
        (app, ui)
    }

    fn tap(app: &mut App, ui: &mut Ui, button: Button) {
        app.handle(
            InputEvent {
                button,
                phase: Phase::Press,
            },
            ui,
        );
    }

    #[test]
    fn ask_only_drafts_start_sends_and_relaunch_stays_quiet() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MARKER);
        remember(&path, "v0.0.1").unwrap();
        let (mut app, mut ui) = launch(dir.path(), Some(AgentKind::Muse), "");
        assert!(matches!(app.overlay, Overlay::Upgrade));
        let count = app.data.main_chat().len();
        let body = app.upgrade.as_ref().unwrap().body.clone();
        tap(&mut app, &mut ui, Button::Start);
        assert!(!app.keyboard_open);
        tap(&mut app, &mut ui, Button::A);
        assert!(app.keyboard_open && app.composer.contains(TAG));
        assert!(!app.composer.contains('\n'));
        assert!(app
            .composer
            .contains(&body.split_whitespace().collect::<Vec<_>>().join(" ")));
        assert!(app.composer.ends_with("What should I try first?"));
        assert_eq!(app.data.main_chat().len(), count);
        let draft = app.composer.clone();
        tap(&mut app, &mut ui, Button::Start);
        assert_eq!(app.data.main_chat().len(), count + 1);
        assert_eq!(app.data.main_chat().last().unwrap().body, draft);
        let (app, _) = launch(dir.path(), Some(AgentKind::Muse), "");
        assert!(matches!(app.overlay, Overlay::None));
        assert!(app.composer.is_empty());
    }

    #[test]
    fn no_replacement_draft_no_hermes_prompt_and_pairing_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MARKER);
        for (agent, draft) in [(AgentKind::Muse, "my draft"), (AgentKind::Hermes, "")] {
            remember(&path, "v0.0.1").unwrap();
            let (mut app, mut ui) = launch(dir.path(), Some(agent), draft);
            let count = app.data.main_chat().len();
            assert!(!app.can_ask_muse());
            tap(&mut app, &mut ui, Button::A);
            assert!(matches!(app.overlay, Overlay::Upgrade));
            tap(&mut app, &mut ui, Button::B);
            assert_eq!(app.composer, draft);
            assert!(!app.keyboard_open);
            assert_eq!(app.data.main_chat().len(), count);
            assert_eq!(fs::read_to_string(&path).unwrap().trim(), TAG);
        }
        remember(&path, "v0.0.1").unwrap();
        let (app, _) = launch(dir.path(), None, "");
        assert!(matches!(app.overlay, Overlay::Welcome));
    }

    #[test]
    fn edited_notes_cannot_follow_an_external_profile_switch_on_either_start_path() {
        for agent in [AgentKind::Muse, AgentKind::Hermes] {
            for keyboard in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
                let mut mock = MockProvider::new();
                mock.profiles[1].agent = Some(agent);
                let mut app = App::with_provider(Theme::new(Mode::Light, 1.), Box::new(mock));
                let mut ui = Ui::new().unwrap();
                app.check_upgrade(dir.path(), true);
                app.tick(&mut ui, 100);
                tap(&mut app, &mut ui, Button::A);
                assert!(app.keyboard_open);
                app.composer.push_str(" Edited.");
                if !keyboard {
                    tap(&mut app, &mut ui, Button::B);
                }
                let count = app.data.main_chat().len();
                app.data.switch_profile("work").unwrap();
                // Start can arrive before the next tick.
                tap(&mut app, &mut ui, Button::Start);
                assert_eq!(app.data.main_chat().len(), count);
                assert!(app.composer.is_empty() && !app.keyboard_open);
            }
        }
    }

    #[test]
    fn profile_refresh_drops_only_an_update_draft_even_while_renaming() {
        for ordinary in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
            let (mut app, mut ui) = launch(dir.path(), Some(AgentKind::Muse), "");
            tap(
                &mut app,
                &mut ui,
                if ordinary { Button::B } else { Button::A },
            );
            if ordinary {
                app.composer = "my draft".into();
            }
            let saved = std::mem::replace(&mut app.composer, "new title".into());
            app.renaming = Some((RenameTarget::Chat("side".into()), saved));
            app.keyboard_open = true;
            app.data.switch_profile("work").unwrap();
            app.tick(&mut ui, 200);
            assert_eq!(app.composer, "new title");
            tap(&mut app, &mut ui, Button::B);
            assert_eq!(app.composer, if ordinary { "my draft" } else { "" });
        }
    }

    #[test]
    fn an_approval_interrupts_the_notes_without_dismissing_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MARKER);
        remember(&path, "v0.0.1").unwrap();
        let (mut app, mut ui) = launch(dir.path(), Some(AgentKind::Muse), "");
        assert!(matches!(app.overlay, Overlay::Upgrade));
        app.data.set_demo_scenario("request");
        app.tick(&mut ui, 200);
        assert!(matches!(app.overlay, Overlay::None));
        assert!(app.upgrade.is_some());
        assert_eq!(fs::read_to_string(path).unwrap().trim(), "v0.0.1");
        assert!(app.data.demo_answers().is_empty());
    }

    #[test]
    fn long_notes_scroll_to_both_ends_on_a_small_screen() {
        let dir = tempfile::tempdir().unwrap();
        remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
        let (mut app, mut ui) = launch(dir.path(), Some(AgentKind::Muse), "");
        let mut canvas = Canvas::new(320, 240);
        app.upgrade.as_mut().unwrap().body = "A new feature for the handheld.\n".repeat(60);
        app.render(&mut canvas, &mut ui, 100);
        let limit = app.upgrade.as_ref().unwrap().limit;
        assert!(limit > 0.);
        for (button, expected) in [(Button::Down, limit), (Button::Up, 0.)] {
            for _ in 0..150 {
                tap(&mut app, &mut ui, button);
            }
            app.render(&mut canvas, &mut ui, 200);
            assert_eq!(app.upgrade.as_ref().unwrap().offset, expected);
        }
        assert!(app.composer.is_empty());
    }
}
