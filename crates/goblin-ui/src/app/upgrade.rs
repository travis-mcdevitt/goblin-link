//! A profile can read notes offline without consuming its paired offer.
use super::*;
#[cfg(test)]
use crate::data::AgentKind;
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const TAG: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const MARKER: &str = "last-update";
const LAST_UNMARKED: &str = "v0.1.1";

// A private test build has no release page. Accept only a full Git commit
// on a dev build, never a URL, branch, or runtime setting.
const NOTES_COMMIT: Option<&str> = option_env!("GOBLIN_TEST_NOTES_COMMIT");
const fn valid_commit(sha: &str) -> bool {
    let bytes = sha.as_bytes();
    if bytes.len() != 40 {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        if !matches!(bytes[i], b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
        i += 1;
    }
    true
}
const _: () = if let Some(sha) = NOTES_COMMIT {
    assert!(valid_commit(sha), "expected a full lowercase Git commit");
    assert!(
        matches!(
            env!("CARGO_PKG_VERSION_PRE").as_bytes(),
            [b'd', b'e', b'v', b'.', _, ..]
        ),
        "test notes require a dev build"
    );
};

fn notes_url() -> String {
    const REPO: &str = "https://github.com/travis-mcdevitt/goblin-link";
    match NOTES_COMMIT {
        Some(sha) => format!("{REPO}/blob/{sha}/RELEASE-NOTES.txt"),
        None => format!("{REPO}/releases/tag/{TAG}"),
    }
}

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

#[derive(Debug, PartialEq, Eq)]
enum Launch {
    Updated,
    Resume,
    Quiet,
}

fn launch_state(path: &Path, tag: &str, prior_ui: bool) -> io::Result<Launch> {
    let Some(current) = version(tag) else {
        return Ok(Launch::Quiet);
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    match file {
        Ok(file) => {
            if !file.metadata()?.is_file() {
                return Ok(Launch::Quiet);
            }
            let mut value = String::new();
            file.take(65).read_to_string(&mut value)?;
            if value.len() <= 64 {
                if let Some(previous) = version(value.trim_end()) {
                    return Ok(match current.cmp(&previous) {
                        std::cmp::Ordering::Greater => Launch::Updated,
                        std::cmp::Ordering::Equal => Launch::Resume,
                        std::cmp::Ordering::Less => Launch::Quiet,
                    });
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if prior_ui && version(LAST_UNMARKED).is_some_and(|v| current > v) {
                return Ok(Launch::Updated);
            }
        }
        Err(e) => return Err(e),
    }
    remember(path, tag)?;
    Ok(Launch::Quiet)
}

const OFFERS: &str = "update-offers";

/// Store only opaque references for this upgrade, including profiles added later.
#[derive(Default)]
struct Offers {
    seen: BTreeSet<String>,
}

impl Offers {
    fn save(&self, path: &Path) -> io::Result<()> {
        let mut lines = vec![TAG];
        lines.extend(self.seen.iter().map(String::as_str));
        let body = lines.join("\n");
        if body.len() >= 65536 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        remember(path, &body)
    }

    fn load(path: &Path, new_update: bool) -> io::Result<Self> {
        let mut text = String::new();
        match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) if file.metadata()?.is_file() => {
                file.take(65537).read_to_string(&mut text)?;
                if text.len() > 65536 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        let mut lines = text.lines();
        if let Some(tag) = lines.next() {
            if tag == TAG {
                return Ok(Self {
                    seen: lines.map(String::from).collect(),
                });
            }
            if version(tag).is_none() || version(tag) > version(TAG) {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        if new_update {
            Ok(Self::default())
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    }
}

pub(super) struct Notice {
    path: PathBuf,
    facts: String,
    offers: Offers,
    shown: Option<Audience>,
    body: String,
    offset: f32,
    limit: f32,
}

// Release text uses plain headings. Never infer a provider from words in prose.
fn section<'a>(facts: &'a str, heading: &str) -> Option<&'a str> {
    facts.split("\n\n").find_map(|part| {
        let (name, text) = part.split_once('\n')?;
        (name == heading && !text.trim().is_empty()).then_some(text.trim())
    })
}

// The first line of each relevant section doubles as its short summary.
// Keep the draft brief even if a later release uses longer paragraphs.
fn highlights(facts: &str, kind: Option<crate::data::AgentKind>) -> String {
    [
        section(facts, "Device"),
        kind.and_then(|k| section(facts, k.label())),
    ]
    .into_iter()
    .flatten()
    .filter_map(|part| part.lines().next())
    .filter(|line| line.len() <= 96 && !line.contains("://"))
    .map(|line| format!("{line} "))
    .collect()
}

#[derive(PartialEq)]
struct Audience {
    profile: String,
    recipient: Option<(String, u64)>,
    kind: Option<crate::data::AgentKind>,
}

impl Audience {
    fn current(data: &dyn DataProvider) -> Option<Self> {
        let active = data.update_profile()?;
        let profile = active.profile_ref.as_deref()?;
        let id = profile.strip_prefix("profile-")?;
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self {
            profile: profile.to_owned(),
            recipient: data
                .update_target()
                .map(|(key, epoch)| (key.to_owned(), epoch)),
            kind: active.agent.filter(|_| active.paired),
        })
    }
}

impl App {
    /// Read only the tag and the changelog compiled into this UI.
    pub fn check_upgrade(&mut self, data: &Path, prior_ui: bool) {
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
        self.prepare_upgrade(data, prior_ui, body);
    }

    fn prepare_upgrade(&mut self, data: &Path, prior_ui: bool, body: &str) {
        let path = data.join(MARKER);
        let new_update = match launch_state(&path, TAG, prior_ui) {
            Ok(Launch::Updated) => true,
            Ok(Launch::Resume) => false,
            _ => return,
        };
        let Ok(offers) = Offers::load(&data.join(OFFERS), new_update) else {
            return;
        };
        self.upgrade = Some(Notice {
            path,
            facts: body.trim().to_owned(),
            offers,
            shown: None,
            body: String::new(),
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
            && self.messages.focused().is_none()
            && self.talk_button.is_none()
            && !self.keyboard_open
            && self.composer.is_empty()
            && self.data.call().is_none()
            && self.waiting_request().is_none()
            && !self.request_just_left();
        let Some(notes) = &mut self.upgrade else {
            return false;
        };
        let target = Audience::current(self.data.as_ref());
        if matches!(self.overlay, Overlay::Upgrade) {
            if !clear || notes.shown != target {
                notes.shown = None;
                self.overlay = Overlay::None;
                return true;
            }
            return false;
        }
        if !clear
            || !self.welcomed
            || !matches!(self.overlay, Overlay::None)
            || self.toast.is_some()
        {
            return false;
        }
        let Some(target) = target else {
            return false;
        };
        let key = target
            .recipient
            .as_ref()
            .map_or(&target.profile, |(key, _)| key);
        if notes.offers.seen.contains(key) {
            return false;
        }
        let device = section(&notes.facts, "Device");
        let specific = target.kind.and_then(|k| section(&notes.facts, k.label()));
        let legacy = (!notes.facts.starts_with("Device\n")
            && !notes.facts.starts_with("Hermes\n")
            && !notes.facts.starts_with("Muse\n"))
        .then_some(notes.facts.as_str());
        let help = target
            .recipient
            .is_some()
            .then_some("An optional message helps your agent understand this app update.");
        notes.body = [help, device, legacy, specific]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n\n");
        if notes.body.is_empty() {
            notes.body = "Goblin Link has been updated.".into();
        }
        notes.shown = Some(target);
        notes.offset = 0.;
        notes.limit = 0.;
        self.overlay = Overlay::Upgrade;
        true
    }

    fn current_notice(&self) -> bool {
        self.composer.is_empty()
            && self.data.active_chat() == MAIN_CHAT
            && self.waiting_request().is_none()
            && self.upgrade.as_ref().is_some_and(|n| {
                n.shown.is_some() && n.shown == Audience::current(self.data.as_ref())
            })
    }
    fn can_ask(&self) -> bool {
        self.current_notice() && self.data.update_target().is_some()
    }

    // Both Start shortcuts pass here. Also clear the draft before drawing
    // another profile, even if a rename has temporarily borrowed the keyboard.
    pub(super) fn discard_stale_upgrade_draft(&mut self) -> bool {
        let Some((key, epoch)) = &self.upgrade_draft else {
            return false;
        };
        if self.data.update_target() == Some((key.as_str(), *epoch)) {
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
        if !self.current_notice() || self.data.call().is_some() || self.request_just_left() {
            return;
        }
        let ask = ev.just_pressed(Button::A) && self.can_ask();
        if ask || ev.just_pressed(Button::B) {
            let Some(notes) = &mut self.upgrade else {
                return;
            };
            let Some(shown) = notes.shown.take() else {
                return;
            };
            notes.offers.seen.insert(shown.profile);
            if let Some((key, _)) = &shown.recipient {
                notes.offers.seen.insert(key.clone());
            }
            if notes
                .offers
                .save(&notes.path.with_file_name(OFFERS))
                .and_then(|_| remember(&notes.path, TAG))
                .is_err()
            {
                eprintln!("Could not save the update marker");
            }
            if ask {
                self.upgrade_draft = shown.recipient;
                let name: String = self
                    .data
                    .agent_name()
                    .chars()
                    .filter(|c| c.is_alphanumeric() || " -_".contains(*c))
                    .take(32)
                    .collect();
                let greeting = if name.trim().is_empty() || name == "Goblin Link" {
                    String::new()
                } else {
                    format!("Hi {}, ", name.trim())
                };
                self.composer = format!(
                    "{greeting}I updated Goblin Link to {TAG}. {}Please read the release notes for our setup: {}",
                    highlights(&notes.facts, shown.kind), notes_url()
                );
                self.kb = KeyboardState::default();
                self.keyboard_open = true;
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
        let ask = self.can_ask();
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
            &if ask {
                format!("What’s new in {TAG} · {}", self.data.agent_name())
            } else {
                format!("What’s new in {TAG}")
            },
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
            hints = hints.add(Button::A, "Draft message");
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
    fn test_notes_accept_only_a_full_commit() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert!(valid_commit(sha));
        for bad in [
            "",
            "main",
            "https://example.org",
            &sha[..39],
            &sha.to_uppercase(),
            &format!("{sha}/other"),
            &"/".repeat(40),
        ] {
            assert!(!valid_commit(bad));
        }
    }

    #[test]
    fn fresh_legacy_relaunch_rollback_and_numeric_upgrades() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MARKER);
        let first = "v0.1.1-dev.1";
        assert_eq!(launch_state(&path, first, false).unwrap(), Launch::Quiet);
        assert_eq!(launch_state(&path, first, true).unwrap(), Launch::Resume);
        fs::remove_file(&path).unwrap();
        assert_eq!(launch_state(&path, first, true).unwrap(), Launch::Updated);
        // Quitting without dismissing must not count as a dismissal.
        assert_eq!(launch_state(&path, first, true).unwrap(), Launch::Updated);
        remember(&path, first).unwrap();
        for tag in ["v0.1.1-dev.2", "v0.1.1-dev.10", "v1.2.0"] {
            assert_eq!(launch_state(&path, tag, false).unwrap(), Launch::Updated);
            remember(&path, tag).unwrap();
            assert_eq!(launch_state(&path, tag, true).unwrap(), Launch::Resume);
            assert_eq!(launch_state(&path, first, true).unwrap(), Launch::Quiet);
            assert_eq!(launch_state(&path, tag, true).unwrap(), Launch::Resume);
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "v1.2.0\n");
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
            assert_eq!(launch_state(&path, "v1.2.0", true).unwrap(), Launch::Quiet);
        }
        fs::remove_file(&path).unwrap();
        let other = dir.path().join("other");
        fs::write(&other, "v0.1.0").unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        assert!(launch_state(&path, TAG, true).is_err());
        assert_eq!(fs::read_to_string(other).unwrap(), "v0.1.0");
    }

    fn launch(data: &Path, agent: Option<AgentKind>, draft: &str) -> (App, Ui) {
        let mut mock = MockProvider::new();
        mock.name = "Pip".into();
        mock.profiles[0].agent = agent;
        mock.profiles[0].pairing_ref =
            agent.map(|kind| format!("{}-{:032x}", kind.label().to_lowercase(), 1));
        mock.profiles[0].paired = agent.is_some();
        let mut app = App::with_provider(Theme::new(Mode::Light, 1.), Box::new(mock));
        let mut ui = Ui::new().unwrap();
        app.composer = draft.into();
        app.prepare_upgrade(
            data,
            true,
            "Device\nAfter an update\n\nMuse\nTry video\n\nHermes\nPress Y",
        );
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
    fn draft_summaries_use_only_short_relevant_leads() {
        let facts = "Device\nChat.\nDetails.\n\nMuse\nVideo.\nMore.\n\nHermes\nPins.\nMore.";
        assert_eq!(highlights(facts, Some(AgentKind::Muse)), "Chat. Video. ");
        assert_eq!(highlights(facts, Some(AgentKind::Hermes)), "Chat. Pins. ");
        assert_eq!(highlights(facts, None), "Chat. ");
        let long = format!("Device\n{}\n\nMuse\nhttps://example.org", "x".repeat(97));
        assert!(highlights(&long, Some(AgentKind::Muse)).is_empty());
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
        assert!(body.contains("optional message helps your agent understand this app update"));
        assert!(app.composer.contains("After an update Try video"));
        assert!(!app.composer.contains("Press Y"));
        assert_eq!(
            app.composer
                .split_whitespace()
                .filter(|word| word.starts_with("https://"))
                .collect::<Vec<_>>(),
            [notes_url()]
        );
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
    fn rollback_cannot_resume_an_old_unfinished_offer() {
        let dir = tempfile::tempdir().unwrap();
        remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
        let (app, _) = launch(dir.path(), Some(AgentKind::Muse), "");
        assert!(matches!(app.overlay, Overlay::Upgrade));
        remember(&dir.path().join(MARKER), "v99.0.0").unwrap();
        let (app, _) = launch(dir.path(), Some(AgentKind::Muse), "");
        assert!(app.upgrade.is_none());
    }

    #[test]
    fn ordinary_drafts_and_unpaired_profiles_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
        let (app, _) = launch(dir.path(), Some(AgentKind::Muse), "my draft");
        assert!(!app.can_ask());
        assert!(matches!(app.overlay, Overlay::None));
        assert_eq!(app.composer, "my draft");
        let (app, _) = launch(dir.path(), None, "");
        assert!(matches!(app.overlay, Overlay::Welcome));
    }

    #[test]
    fn each_profile_sees_general_and_only_its_provider_changes() {
        let dir = tempfile::tempdir().unwrap();
        remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
        let (mut app, mut ui) = launch(dir.path(), Some(AgentKind::Hermes), "");
        let body = &app.upgrade.as_ref().unwrap().body;
        assert!(body.contains("After an update") && body.contains("Press Y"));
        assert!(!body.contains("video") && !body.contains("Muse"));
        tap(&mut app, &mut ui, Button::B);
        app.data.rename_profile("personal", "renamed").unwrap();
        app.tick(&mut ui, 200);
        assert!(matches!(app.overlay, Overlay::None));
        app.data.switch_profile("work").unwrap();
        app.tick(&mut ui, 300);
        assert!(matches!(app.overlay, Overlay::Upgrade));
        let body = &app.upgrade.as_ref().unwrap().body;
        assert!(
            body.contains("video") && !body.contains("Press Y") && body.contains("After an update")
        );
        tap(&mut app, &mut ui, Button::A);
        assert!(!app.composer.contains("Hermes"));
        assert!(app.composer.starts_with("Hi Pip, "));
        let (app, _) = launch(dir.path(), Some(AgentKind::Hermes), "");
        assert!(matches!(app.overlay, Overlay::None));
    }

    #[test]
    fn damaged_profile_does_not_hide_another_pairings_offer() {
        let dir = tempfile::tempdir().unwrap();
        remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
        let mut mock = MockProvider::new();
        mock.profiles[1].agent = Some(AgentKind::Hermes);
        mock.profiles[1].pairing_ref = None;
        let mut app = App::with_provider(Theme::new(Mode::Light, 1.), Box::new(mock));
        let mut ui = Ui::new().unwrap();
        app.prepare_upgrade(dir.path(), true, "Muse\nVideo\n\nHermes\nCommands");
        app.tick(&mut ui, 100);
        assert!(matches!(app.overlay, Overlay::Upgrade));
        assert!(app.upgrade.as_ref().unwrap().body.contains("Video"));
        tap(&mut app, &mut ui, Button::B);
        app.data.switch_profile("work").unwrap();
        app.tick(&mut ui, 200);
        assert!(matches!(app.overlay, Overlay::Upgrade));
        assert!(!app.can_ask());
        tap(&mut app, &mut ui, Button::A);
        assert!(app.composer.is_empty());
    }

    #[test]
    fn same_provider_survives_relaunch_switch_and_rename_without_repeating() {
        let dir = tempfile::tempdir().unwrap();
        remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
        let (mut app, mut ui) = launch(dir.path(), Some(AgentKind::Muse), "");
        tap(&mut app, &mut ui, Button::B);
        let (mut app, mut ui) = launch(dir.path(), Some(AgentKind::Muse), "");
        app.data.rename_profile("work", "elsewhere").unwrap();
        app.data.switch_profile("elsewhere").unwrap();
        app.tick(&mut ui, 300);
        assert!(matches!(app.overlay, Overlay::Upgrade));
        tap(&mut app, &mut ui, Button::B);
        for (i, name) in ["personal", "elsewhere"].iter().enumerate() {
            app.data.switch_profile(name).unwrap();
            app.tick(&mut ui, 400 + i as u64);
            assert!(matches!(app.overlay, Overlay::None));
        }
        let state = fs::read_to_string(dir.path().join(OFFERS)).unwrap();
        assert_eq!(state.lines().count(), 5);
        assert!(!state.contains("elsewhere") && !state.contains("personal"));
    }

    #[test]
    fn only_a_real_upgrade_offers_later_pairings() {
        for fresh in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            if !fresh {
                remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
                let (mut app, mut ui) = launch(dir.path(), None, "");
                assert!(matches!(app.overlay, Overlay::Welcome));
                tap(&mut app, &mut ui, Button::B);
                app.tick(&mut ui, 200);
                assert!(matches!(app.overlay, Overlay::Upgrade));
                assert!(!app.can_ask());
                tap(&mut app, &mut ui, Button::A);
                assert!(app.composer.is_empty());
                tap(&mut app, &mut ui, Button::B);
                app.tick(&mut ui, 300);
                assert!(matches!(app.overlay, Overlay::None));
            } else {
                let mut app =
                    App::with_provider(Theme::new(Mode::Light, 1.), Box::new(MockProvider::new()));
                app.check_upgrade(dir.path(), false);
                assert!(app.upgrade.is_none());
            }
            let (app, _) = launch(dir.path(), Some(AgentKind::Muse), "");
            assert_eq!(app.can_ask(), !fresh);
        }
    }

    #[test]
    fn profiles_added_after_dismissal_and_replacements_get_one_offer_each() {
        let dir = tempfile::tempdir().unwrap();
        remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
        let (mut app, mut ui) = launch(dir.path(), Some(AgentKind::Muse), "");
        tap(&mut app, &mut ui, Button::B);
        for (id, eligible) in [(3, true), (3, false), (4, true), (4, false)] {
            let mut mock = MockProvider::new();
            let name = mock.create_profile().unwrap();
            mock.switch_profile(&name).unwrap();
            let added = mock.profiles.last_mut().unwrap();
            added.paired = true;
            added.agent = Some(AgentKind::Muse);
            added.pairing_ref = Some(format!("muse-{id:032x}"));
            let mut app = App::with_provider(Theme::new(Mode::Light, 1.), Box::new(mock));
            app.prepare_upgrade(dir.path(), true, "Device\nGeneral");
            app.tick(&mut ui, 100);
            assert_eq!(app.can_ask(), eligible);
            if eligible {
                tap(&mut app, &mut ui, Button::B);
            }
        }
    }

    #[test]
    fn unknown_and_offline_get_read_only_notes_then_one_verified_offer() {
        for unknown in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
            let mut mock = MockProvider::new();
            if unknown {
                mock.profiles[0].agent = None;
            } else {
                mock.device.link = goblin_ui_kit::widgets::LinkState::Reconnecting;
            }
            let mut app = App::with_provider(Theme::new(Mode::Light, 1.), Box::new(mock));
            let mut ui = Ui::new().unwrap();
            app.prepare_upgrade(
                dir.path(),
                true,
                "Device\nGeneral\n\nMuse\nVideo\n\nHermes\nCommands",
            );
            app.tick(&mut ui, 100);
            assert!(matches!(app.overlay, Overlay::Upgrade));
            assert!(!app.can_ask());
            let body = &app.upgrade.as_ref().unwrap().body;
            assert!(body.contains("General") && !body.contains("Commands"));
            assert_eq!(body.contains("Video"), !unknown);
            tap(&mut app, &mut ui, Button::A);
            assert!(app.composer.is_empty());
            tap(&mut app, &mut ui, Button::B);
            let (mut app, mut ui) = launch(dir.path(), Some(AgentKind::Muse), "");
            assert!(app.can_ask());
            tap(&mut app, &mut ui, Button::B);
            let (app, _) = launch(dir.path(), Some(AgentKind::Muse), "");
            assert!(matches!(app.overlay, Overlay::None));
        }
    }

    #[test]
    fn hermes_message_is_explicit_and_never_includes_muse_facts() {
        let dir = tempfile::tempdir().unwrap();
        remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
        let (mut app, mut ui) = launch(dir.path(), Some(AgentKind::Hermes), "");
        let count = app.data.main_chat().len();
        tap(&mut app, &mut ui, Button::A);
        assert_eq!(app.data.main_chat().len(), count);
        assert!(
            app.composer.contains("After an update Press Y") && !app.composer.contains("video")
        );
        tap(&mut app, &mut ui, Button::Start);
        assert_eq!(app.data.main_chat().len(), count + 1);
    }

    #[test]
    fn edited_notes_cannot_follow_an_external_profile_switch_on_either_start_path() {
        for agent in [AgentKind::Muse, AgentKind::Hermes] {
            for keyboard in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
                let mut mock = MockProvider::new();
                mock.profiles[1].agent = Some(agent);
                mock.profiles[1].pairing_ref =
                    Some(format!("{}-{:032x}", agent.label().to_lowercase(), 2));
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
    fn pending_question_cannot_consume_the_edited_update() {
        let dir = tempfile::tempdir().unwrap();
        remember(&dir.path().join(MARKER), "v0.0.1").unwrap();
        let (mut app, mut ui) = launch(dir.path(), Some(AgentKind::Hermes), "");
        tap(&mut app, &mut ui, Button::A);
        app.composer.push_str(" Edited.");
        let draft = app.composer.clone();
        app.data.set_demo_scenario("request");
        app.tick(&mut ui, 200);
        let count = app.data.main_chat().len();
        tap(&mut app, &mut ui, Button::Start);
        assert_eq!(app.composer, draft);
        assert!(app.data.demo_answers().is_empty());
        assert_eq!(app.data.main_chat().len(), count);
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
