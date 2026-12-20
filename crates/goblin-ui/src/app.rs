//! Application state and the screen router.
//!
//! [`App`] owns the theme, the mock data provider, the navigation stack and all transient UI
//! state (composer, keyboard, overlays, toast). It is rendered head-lessly into a
//! [`goblin_ui_kit::Canvas`] by [`App::render`], which the SDL shell and the screenshot/golden
//! paths all share. Input arrives as [`goblin_ui_kit::InputEvent`]s through [`App::handle`].

use goblin_ui_kit::widgets::{
    ConfirmDialog, Header, Hints, KeyboardState, LinkState, ListRow, Painter, TextRole, Toast,
    ToastKind,
};
use goblin_ui_kit::{
    AvatarSize, Button, Canvas, Color, FocusId, Icon, InputEvent, Mode, Phase, Rect, Theme, Ui,
};

use crate::data::{ConsentKind, DataProvider, MockProvider, MAIN_CHAT};

mod commands;
mod messages;
mod screens;
mod upgrade;

/// A screen in the router.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// Main chat.
    Chat,
    /// Settings.
    Settings,
}

impl Screen {
    fn key(self) -> u64 {
        self as u64
    }
}

/// An active overlay on top of the current screen.
#[derive(Clone, Copy)]
enum Overlay {
    None,
    Voice {
        level: f32,
        start_ms: u64,
    },
    Confirm {
        title: &'static str,
        message: &'static str,
        confirm: &'static str,
        danger: bool,
        focus: u8,
        /// What confirming does.
        then: ConfirmAction,
    },
    /// Full-screen picture and clip viewer over the chat's media.
    Viewer {
        index: usize,
    },
    /// Actions for the focused chat bubble.
    Messages,
    /// The navigation panel: slides in from the left, as in the Muse app.
    Panel {
        focus: usize,
    },
    /// What can be done with the profile named in `App::sheet_profile`. `armed` is the row
    /// that asked to be pressed again (unpair, delete).
    Profile {
        focus: usize,
        armed: Option<usize>,
    },
    /// Which kind of agent the profile named in `App::sheet_profile` is to be paired with:
    /// Muse (0) or a Hermes Agent (1).
    Provider {
        focus: u8,
    },
    /// What a Hermes Agent can be told in one press (Y in the chat), as `App::sheet` has it.
    Commands,
    /// Pairing a profile with its agent (the state is the provider's).
    Pairing,
    /// First run: nothing is paired yet. A starts pairing the profile in use.
    Welcome,
    Upgrade,
    /// The buttons for where the owner is (Select), listed in `App::controls`.
    Controls,
    /// Something Muse built, named in `App::sheet_build`: approve or turn down one that is
    /// waiting, remove one that is installed (`armed`: asked to be pressed again).
    Build {
        focus: usize,
        armed: bool,
    },
}

/// What the keyboard is naming, while it holds a name instead of a message.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RenameTarget {
    /// A side chat, by id.
    Chat(String),
    /// A profile, by its present name.
    Profile(String),
}

/// A profile name from what was typed: spaces become hyphens, and it must then be 1 to 32
/// letters, digits, hyphens or underscores (it names a folder on the card).
fn profile_name_from(typed: &str) -> Result<String, &'static str> {
    let name: String = typed
        .trim()
        .chars()
        .map(|c| if c == ' ' { '-' } else { c })
        .collect();
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(name)
    } else {
        Err("Use up to 32 letters, digits, - or _")
    }
}

/// The picture that stands for a Hermes Agent until it has one of its own: Nous Research's.
fn hermes_face(mode: Mode) -> Option<&'static goblin_ui_kit::Image> {
    static FACES: std::sync::OnceLock<[Option<goblin_ui_kit::Image>; 2]> =
        std::sync::OnceLock::new();
    let faces = FACES.get_or_init(|| {
        let files: [&[u8]; 2] = [
            include_bytes!("../../../assets/hermes/nous-girl.png"),
            include_bytes!("../../../assets/hermes/nous-girl-dark.png"),
        ];
        files.map(|png| goblin_ui_kit::Image::decode_png(png).ok())
    });
    faces[usize::from(mode == Mode::Dark)].as_ref()
}

/// The mark that stands for Muse where an agent is chosen: the one its own app shows.
fn muse_mark() -> Option<&'static goblin_ui_kit::Image> {
    static MARK: std::sync::OnceLock<Option<goblin_ui_kit::Image>> = std::sync::OnceLock::new();
    MARK.get_or_init(|| {
        goblin_ui_kit::Image::decode_png(include_bytes!("../../../assets/muse/muse-mark.png")).ok()
    })
    .as_ref()
}

/// One thing the profile sheet offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileAction {
    Switch,
    Rename,
    Pair,
    Unpair,
    Delete,
}

/// The profile sheet's rows for `p`.
fn profile_actions(p: &crate::data::ProfileEntry) -> Vec<(ProfileAction, &'static str)> {
    let mut out = Vec::new();
    // Pairing comes first for a profile with no agent: there is nothing to switch to yet.
    if !p.paired {
        out.push((ProfileAction::Pair, "Pair with an agent"));
    }
    if !p.active {
        out.push((ProfileAction::Switch, "Switch to this profile"));
    }
    // A Hermes is unpaired first: its link is spent, and pairing again needs a new one.
    if p.paired && p.agent != Some(crate::data::AgentKind::Hermes) {
        out.push((ProfileAction::Pair, "Pair again"));
    }
    out.push((ProfileAction::Rename, "Rename"));
    if p.paired {
        out.push((ProfileAction::Unpair, "Unpair"));
    }
    if !p.active {
        out.push((ProfileAction::Delete, "Delete"));
    }
    out
}

/// What a confirmation dialog does when confirmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfirmAction {
    /// Forget the side chat named in `App::forget_chat` (on this device only).
    ForgetChat,
    /// Nothing (demo dialogs).
    Nothing,
}

/// One row of the chat list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelItem {
    /// The main chat.
    Main,
    /// Start a side chat.
    NewChat,
    /// A side chat (index into the provider's list).
    Side(usize),
}

/// How long a new message takes to rise in.
const APPEAR_MS: u64 = 180;

/// How long the panel takes to slide in and out (the app's is about 230 ms).
const PANEL_IN_MS: u32 = 180;
const PANEL_OUT_MS: u32 = 130;

/// A transient toast with an expiry time.
struct ActiveToast {
    kind: ToastKind,
    title: String,
    body: String,
    expires_ms: u64,
}

/// The application.
pub struct App {
    #[cfg(feature = "live-video")]
    video_on_screen: bool,
    /// The active theme (re-themed live from Settings).
    pub theme: Theme,
    /// The data provider (mock for demos and tests, live IPC on the device).
    pub data: Box<dyn DataProvider>,
    /// The screens open over the chat, the last one in front.
    stack: Vec<Screen>,
    /// Scroll offset per screen key.
    scroll: Vec<(u64, f32)>,
    /// Content height measured last render (for scroll clamping) per screen key.
    content_h: Vec<(u64, f32)>,
    /// Composer text.
    composer: String,
    messages: messages::Browser,
    /// Whether the on-screen keyboard is open.
    keyboard_open: bool,
    /// X went down on a keyboard and is still down, so its repeats delete.
    x_erasing: bool,
    /// Renaming a side chat: its id, and the message draft set aside while the keyboard
    /// holds the title.
    renaming: Option<(RenameTarget, String)>,
    /// Keyboard state.
    kb: KeyboardState,
    /// Active overlay.
    overlay: Overlay,
    /// Active toast.
    toast: Option<ActiveToast>,
    /// Screen pinned to its bottom: the next render scrolls to the newly measured end.
    pin_bottom: Option<u64>,
    /// Older messages were put in front of the chat: the scroll range it had before, so the
    /// next render keeps the same messages on screen.
    hold_view: Option<f32>,
    /// The chat is near its oldest message on screen: ask for older ones on the next tick.
    want_older: bool,
    /// Whether the agent was busy at the last tick (to switch the mascot on changes only).
    was_busy: bool,
    /// The agent's own avatar, once the daemon has prepared it.
    avatar: Option<crate::media::AvatarAssets>,
    /// A published revision is immutable, even when none of its files decode.
    avatar_dir_seen: Option<String>,
    /// The avatar frame shown last tick (a change means a redraw).
    avatar_frame_seen: Option<usize>,
    /// Decoded pictures for media tiles and the viewer.
    pics: crate::media::PictureCache,
    /// The profile the profile sheet is about.
    sheet_profile: String,
    /// The built item the build sheet is about.
    sheet_build: String,
    /// That item as the last frame's sheet showed it, and whether the sheet showed all of
    /// it. Only what was on the screen can be installed from it.
    sheet_shown: Option<(goblin_ipc::types::BuildItem, bool)>,
    /// The request waiting in the open chat as of the last tick: a change is drawn.
    request_seen: Option<goblin_ipc::types::RequestView>,
    /// When the open chat last went from a request waiting to none. A card that is taken
    /// away leaves the replies where its answers were, under the same focus, and a press
    /// already on its way was meant for the card: for a moment after, the buttons on
    /// that row do nothing (see [`App::request_just_left`]).
    request_left: Option<u64>,
    /// The request whose card the last frame drew, and how much of it that card showed.
    /// Only what was on the screen can be answered from it (see [`App::chat_request`]).
    /// A card counts as drawn when nothing lay over it: no keyboard, no overlay.
    card_shown: Option<(goblin_ipc::types::RequestView, screens::CardLayout)>,
    /// Where the last frame drew a Hermes's steps (see [`App::show_steps`]), and the step of
    /// its dots that was drawn.
    steps_shown: Option<Rect>,
    dots_drawn: u64,
    /// The id of the request whose card was last drawn with nothing over it, kept while
    /// the keyboard or the recorder covers it: what is typed or said in the chat may answer
    /// that card, and no other that came meanwhile.
    card_seen: Option<String>,
    /// That request with the answers its card offered, and since when they have been on
    /// screen without a break. Its buttons answer nothing for a first moment, so a press
    /// already on its way does not decide it. The moment starts again whenever what is
    /// offered changes or comes back: other words, a card that was covered, answers that
    /// were not there before (a card that became whole at a smaller text size).
    answers_shown: Option<(goblin_ipc::types::RequestView, u64)>,
    /// The first-run card has been shown (or was not needed) this session.
    welcomed: bool,
    upgrade: Option<upgrade::Notice>,
    upgrade_draft: Option<(String, u64)>,
    /// What the controls sheet lists.
    controls: Vec<(Button, &'static str)>,
    /// The row of the chat list the controls were opened over, to go back to.
    controls_over_list: Option<usize>,
    /// The controls were opened over the command sheet, to go back to.
    controls_over_commands: bool,
    /// The command sheet, while it is open.
    sheet: commands::Sheet,
    /// What A does on the focused row of Settings, where it is not a setting to change.
    settings_a_does: Option<&'static str>,
    /// The page of Settings that is showing.
    settings_tab: screens::SettingsTab,
    /// The media the viewer steps through (the open chat's, in order).
    viewer_items: Vec<crate::media::Media>,
    /// The clip being played in the viewer, and its newest frame.
    player: Option<crate::media::ClipPlayer>,
    player_frame: Option<goblin_ui_kit::Image>,
    /// The clip in the viewer is paused at this many seconds in (its last frame stays up).
    clip_paused: Option<f32>,
    /// How far the playing clip has got, and its length once known, both in seconds.
    clip_pos: f32,
    clip_len: Option<std::sync::mpsc::Receiver<Option<f32>>>,
    clip_secs: Option<f32>,
    /// The focus ring is mid-glide (keeps frames coming).
    ring_moving: bool,
    last_tick_ms: u64,
    /// Scroll positions as drawn: they ease toward the targets in `scroll`.
    scroll_shown: Vec<(u64, f32)>,
    /// When the newest message appeared, and how many the chat had before it (for its
    /// rise-in).
    appear: Option<(u64, usize)>,
    turns_seen: usize,
    chat_seen: String,
    /// The avatar's growth during a call: 0 normal, 1 call size.
    call_avatar: goblin_ui_kit::anim::Tween,
    /// The reply choices last seen, to move focus to them when Muse offers new ones.
    pills_seen: String,
    /// Focus to take on the next frame.
    focus_request: Option<FocusId>,
    /// The screen and item whose focus was last brought into view, and whether the view is
    /// still on its way there.
    focus_scrolled: Option<(u64, FocusId)>,
    focus_settling: bool,
    /// The provider's settings revision last applied to the theme.
    settings_seen: u64,
    /// The panel's slide: 0 closed, 1 open.
    panel_anim: goblin_ui_kit::anim::Tween,
    /// The panel is sliding out; the overlay closes when it has.
    panel_closing: bool,
    /// The slide is in progress this frame (keeps the loop drawing).
    panel_moving: bool,
    /// What to do once the panel has closed (activating a row closes first).
    panel_then: Option<PanelItem>,
    talk_button: Option<Button>,
    talk_start_ms: u64,
    /// Demo screens only: how long the voice note shown has already run.
    voice_demo_ms: u64,
    panel_chat: Option<String>,
    forget_chat: Option<String>,
    /// Height of the floating header band over the chat (set each frame).
    chat_top_inset: f32,
    /// Height of the body area last frame (for paging).
    body_h: f32,
    /// System volume (NextUI's, changed by the volume keys), polled; `None` off NextUI.
    sysvol: Option<goblin_platform::sysvol::SystemVolume>,
    /// When the volume was last polled, and until when its bar shows.
    sysvol_polled_ms: u64,
    sysvol_hud_until_ms: u64,
    /// Read the system volume (off in tests and screenshots).
    pub watch_system_volume: bool,
    /// Settings: reduce motion.
    pub reduce_motion: bool,
    /// Whether to draw the FPS overlay.
    pub show_fps: bool,
    /// Measured frame time in ms (for the overlay).
    pub frame_ms: f32,
    /// Where the last frame's time went, in ms: before the body (theme, avatar, header
    /// band), the body, the header and hint bar, and everything after (overlays, ring).
    pub phase_ms: [f32; 4],
    /// Quit requested.
    pub quit: bool,
    /// Whether a redraw is needed.
    dirty: bool,
    /// Draw a fixed clock (golden images and screenshots stay reproducible).
    pub fixed_clock: bool,
    clock_text: String,
    /// The current animation clock.
    now_ms: u64,
    /// The screen key rendered last frame, so focus memory only restores on screen entry.
    last_key: Option<u64>,
}

/// How often the system volume is read, and how long its bar shows after a change.
const SYSVOL_POLL_MS: u64 = 150;
const SYSVOL_HUD_MS: u64 = 1500;

impl App {
    /// Builds the app with the mock provider.
    pub fn new(theme: Theme) -> Self {
        Self::with_provider(theme, Box::new(MockProvider::new()))
    }

    /// Builds the app over any data provider.
    pub fn with_provider(theme: Theme, data: Box<dyn DataProvider>) -> Self {
        App {
            theme,
            data,
            stack: Vec::new(),
            scroll: Vec::new(),
            content_h: Vec::new(),
            composer: String::new(),
            messages: messages::Browser::default(),
            keyboard_open: false,
            x_erasing: false,
            renaming: None,
            kb: KeyboardState::default(),
            overlay: Overlay::None,
            toast: None,
            was_busy: false,
            avatar: None,
            avatar_dir_seen: None,
            avatar_frame_seen: None,
            pics: crate::media::PictureCache::default(),
            sheet_profile: String::new(),
            sheet_build: String::new(),
            sheet_shown: None,
            request_seen: None,
            request_left: None,
            card_shown: None,
            steps_shown: None,
            dots_drawn: 0,
            card_seen: None,
            answers_shown: None,
            welcomed: false,
            upgrade: None,
            upgrade_draft: None,
            controls: Vec::new(),
            controls_over_list: None,
            controls_over_commands: false,
            sheet: commands::Sheet::default(),
            settings_a_does: None,
            settings_tab: screens::SettingsTab::ALL[0],
            viewer_items: Vec::new(),
            player: None,
            player_frame: None,
            clip_paused: None,
            clip_pos: 0.0,
            clip_len: None,
            clip_secs: None,
            ring_moving: false,
            last_tick_ms: 0,
            scroll_shown: Vec::new(),
            appear: None,
            turns_seen: 0,
            chat_seen: String::new(),
            call_avatar: goblin_ui_kit::anim::Tween::new(0.0),
            pills_seen: String::new(),
            focus_request: None,
            focus_scrolled: None,
            focus_settling: false,
            settings_seen: 0,
            panel_anim: goblin_ui_kit::anim::Tween::new(0.0),
            panel_closing: false,
            panel_moving: false,
            panel_then: None,
            talk_button: None,
            talk_start_ms: 0,
            voice_demo_ms: 0,
            panel_chat: None,
            forget_chat: None,
            chat_top_inset: 0.0,
            body_h: 0.0,
            sysvol: None,
            sysvol_polled_ms: 0,
            sysvol_hud_until_ms: 0,
            watch_system_volume: false,
            pin_bottom: None,
            hold_view: None,
            want_older: false,
            reduce_motion: false,
            show_fps: false,
            frame_ms: 0.0,
            phase_ms: [0.0; 4],
            quit: false,
            dirty: true,
            #[cfg(feature = "live-video")]
            video_on_screen: false,
            fixed_clock: true,
            clock_text: String::new(),
            now_ms: 0,
            last_key: None,
        }
    }

    /// The screen in front: the top of the stack, or the chat under everything.
    fn active(&self) -> Screen {
        self.stack.last().copied().unwrap_or(Screen::Chat)
    }

    /// Whether the UI is currently animating, so the shell keeps rendering at vsync. When this is
    /// false the shell blocks on input and idle CPU falls to near zero; the mascot animates only
    /// in its active states (listening / thinking / speaking), which all coincide with one of the
    /// conditions below, so the top-bar avatar is intentionally static while idle.
    pub fn is_animating(&self) -> bool {
        self.data.animating()
            || self.panel_moving
            || matches!(self.overlay, Overlay::Voice { .. })
            || self.call_avatar.target() != self.call_avatar.value()
            || self.ring_moving
            || self.player.is_some()
            || self.scroll_easing()
            || self.appear.is_some()
    }

    /// Whether the navigation panel is open with a side chat focused (tests).
    pub fn panel_focus_is_side_chat(&self) -> bool {
        match self.overlay {
            Overlay::Panel { focus } => {
                matches!(self.panel_items().get(focus), Some(PanelItem::Side(_)))
            }
            _ => false,
        }
    }

    /// Whether a message that has just arrived is rising into place (tests).
    pub fn message_rising(&self) -> bool {
        self.appear.is_some()
    }

    /// Whether the on-screen keyboard is open.
    pub fn keyboard_open(&self) -> bool {
        self.keyboard_open
    }

    /// Whether the voice-note recorder overlay is open.
    pub fn recording_voice(&self) -> bool {
        matches!(self.overlay, Overlay::Voice { .. })
    }

    /// Decodes pictures on a worker thread instead of while drawing (the app does; the
    /// screenshots and tests leave it off so a frame is complete the first time).
    pub fn decode_pictures_in_background(&mut self) {
        self.pics.decode_in_background();
    }

    /// Whether the frame about to be drawn can be made of sprites alone (see
    /// `goblin_ui_kit::sprites`): the chat as it is while being read, with nothing on it that
    /// moves by itself or that is still drawn in place. The shell asks before each frame and
    /// checks afterwards that nothing was drawn outside a sprite; when in doubt this says no,
    /// and the frame is drawn the plain way.
    pub fn sprite_frame(&self) -> bool {
        self.active() == Screen::Chat
            && matches!(self.overlay, Overlay::None)
            && !self.keyboard_open
            && self.toast.is_none()
            && self.sysvol_hud_until_ms == 0
            && !self.data.speaking()
            && self.appear.is_none()
            && self.data.call().is_none()
            && self.data.mic_level().is_none()
            && (!self.data.agent_busy() || self.only_steps_move())
            && self.data.status().link == LinkState::Connected
            && !self.data.main_chat().is_empty()
            && self.avatar.as_ref().is_some_and(|a| a.poster().is_some())
            && !self.show_fps
    }

    /// While a Hermes works, whether its steps are all that moves on the chat: their bubble
    /// is a sprite, so a frame that only steps its dots is made of sprites too. Not while a
    /// reply streams in, or the avatar plays its clip.
    fn only_steps_move(&self) -> bool {
        self.steps_shown.is_some() && self.avatar_frame_seen.is_none()
    }

    /// Whether a Hermes's steps are shown in the chat while it works: for a Hermes, and
    /// unless its profile turned them off (they are on until then).
    fn show_steps(&self) -> bool {
        self.data.agent_kind() == Some(crate::data::AgentKind::Hermes)
            && self.setting_bool("hermes.show_steps", true)
    }

    /// Where the last frame drew a Hermes's steps, if it did.
    pub fn steps_bubble(&self) -> Option<Rect> {
        self.steps_shown
    }

    /// How long until something on screen changes by itself, when that is sooner than input
    /// can be waited for: the next step of the working dots. The shell sleeps no longer.
    pub fn wake_in(&self, now_ms: u64) -> Option<u64> {
        // Poll the decoder without repainting a frame that has not changed.
        #[cfg(feature = "live-video")]
        if self.data.video_active() {
            return Some(16);
        }
        let step = goblin_ui_kit::widgets::DOT_STEP_MS;
        (self.steps_shown.is_some() && !self.reduce_motion).then(|| step - now_ms % step)
    }

    /// What every sprite's look depends on besides its own content.
    pub fn sprite_salt(&self) -> u64 {
        goblin_ui_kit::widgets::sprite_key(&(
            self.theme.mode == Mode::Dark,
            self.theme.chat_theme.id,
            self.theme.hermes,
            self.theme.scale.to_bits(),
            self.theme.metrics.body.to_bits(),
            self.theme.metrics.row.to_bits(),
            self.theme.avatar.diameter().to_bits(),
            self.reduce_motion,
        ))
    }

    /// Whether a redraw is needed since the last render.
    pub fn needs_redraw(&self) -> bool {
        self.dirty
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    fn scroll_of(&self, key: u64) -> f32 {
        self.scroll
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
            .unwrap_or(0.0)
    }

    /// The scroll position to draw: it eases toward the target set by `set_scroll`.
    fn scroll_shown_of(&self, key: u64) -> f32 {
        self.scroll_shown
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
            .unwrap_or_else(|| self.scroll_of(key))
    }

    /// Whether any drawn scroll position is still catching up with its target.
    fn scroll_easing(&self) -> bool {
        self.scroll_shown
            .iter()
            .any(|(k, v)| (self.scroll_of(*k) - v).abs() > 0.5)
    }

    /// Moves drawn scroll positions toward their targets: about two thirds of the remaining
    /// distance every 60 ms, so a page settles in roughly a fifth of a second. Returns true
    /// while anything moved.
    fn ease_scroll(&mut self, dt_ms: u64) -> bool {
        let instant = self.reduce_motion;
        let k = 1.0 - 0.33f32.powf(dt_ms.min(200) as f32 / 60.0);
        let mut moved = false;
        for i in 0..self.scroll.len() {
            let (key, target) = self.scroll[i];
            let shown = match self.scroll_shown.iter_mut().find(|(kk, _)| *kk == key) {
                Some(e) => &mut e.1,
                None => {
                    self.scroll_shown.push((key, target));
                    continue;
                }
            };
            let diff = target - *shown;
            if diff.abs() <= 0.5 {
                *shown = target;
            } else if instant {
                *shown = target;
                moved = true;
            } else {
                *shown += diff * k;
                moved = true;
            }
        }
        moved
    }

    fn set_scroll(&mut self, key: u64, v: f32) {
        if let Some(e) = self.scroll.iter_mut().find(|(k, _)| *k == key) {
            e.1 = v;
        } else {
            self.scroll.push((key, v));
        }
    }

    fn set_content_h(&mut self, key: u64, v: f32) {
        if let Some(e) = self.content_h.iter_mut().find(|(k, _)| *k == key) {
            e.1 = v;
        } else {
            self.content_h.push((key, v));
        }
    }

    fn content_h_of(&self, key: u64) -> f32 {
        self.content_h
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
            .unwrap_or(0.0)
    }

    fn push(&mut self, s: Screen) {
        self.stack.push(s);
        self.mark_dirty();
    }

    fn pop(&mut self) {
        self.stack.pop();
        self.mark_dirty();
    }

    /// Whether the chat is scrolled back more than half a screen from its newest message
    /// (the same test that draws the "Newest" cue).
    fn chat_scrolled_back(&self) -> bool {
        if self.active() != Screen::Chat {
            return false;
        }
        let key = Screen::Chat.key();
        self.content_h_of(key) - self.scroll_of(key) > self.body_h * 0.5
    }

    /// Only audio playback or the speaking phase of a call moves a pixel avatar.
    /// The original clips play while working or on a call.
    fn avatar_state(&self) -> Option<&'static str> {
        if self.avatar.as_ref().is_some_and(|a| a.has_pixel()) {
            let speaking = self.data.speaking()
                || self
                    .data
                    .call()
                    .is_some_and(|c| c.phase == crate::data::CallPhase::Speaking);
            return speaking.then_some("speaking");
        }
        if self.data.agent_busy() {
            Some("working")
        } else if self.data.call().is_some() {
            Some("idle")
        } else {
            None
        }
    }

    /// Opens a chat (main or side), pinned to its newest message.
    fn open_chat(&mut self, id: &str) {
        self.data.open_chat(id);
        self.close_messages();
        self.check_messages();
        self.show_chat();
    }

    /// Returns to the chat from whatever is over it, pinned to its newest message.
    fn show_chat(&mut self) {
        self.stack.clear();
        self.autoscroll_bottom(Screen::Chat.key());
        self.mark_dirty();
    }

    fn show_toast(&mut self, kind: ToastKind, title: &str, body: &str) {
        self.toast = Some(ActiveToast {
            kind,
            title: title.into(),
            body: body.into(),
            expires_ms: self.now_ms + 2600,
        });
        self.mark_dirty();
    }

    fn update_clock(&mut self, text: String) -> bool {
        if self.clock_text == text {
            return false;
        }
        self.clock_text = text;
        true
    }

    /// Advances time-based state (reply streaming, toast expiry). Call once per frame before
    /// rendering. Returns true if something changed.
    pub fn tick(&mut self, ui: &mut Ui, now_ms: u64) -> bool {
        self.now_ms = now_ms;
        let mut changed = !self.fixed_clock && self.update_clock(local_clock());
        if self.data.pump(now_ms) {
            let older = self.data.take_older_added();
            if older > 0 {
                // Older messages went in above: keep what is on screen where it is (the
                // next render moves the scroll by the height they add), and do not treat
                // them as a message that has just arrived.
                let key = Screen::Chat.key();
                self.hold_view = Some(self.content_h_of(key));
                self.turns_seen += older;
                // Media tiles are numbered in order: a focused one keeps its focus.
                let media: u64 = self
                    .data
                    .main_chat()
                    .iter()
                    .take(older)
                    .map(|t| t.media.len() as u64)
                    .sum();
                if let Some(id) = ui
                    .focus
                    .current()
                    .filter(|id| media > 0 && *id >= screens::MEDIA_FOCUS_BASE)
                {
                    self.focus_request = Some(id + media);
                }
                if let Some((_, from)) = self.appear.as_mut() {
                    *from += older;
                }
            } else if self.messages.focused().is_none() && !self.chat_scrolled_back() {
                // Keep the chat at its newest message while replies arrive, unless the
                // owner is reading further back.
                self.autoscroll_bottom(Screen::Chat.key());
            }
            changed = true;
        }
        changed |= self.discard_stale_upgrade_draft();
        changed |= self.check_messages();
        changed |= self.poll_attachment();
        if std::mem::take(&mut self.want_older) && self.data.load_older() {
            changed = true;
        }
        // A picture finished decoding: its tile can show it now.
        if self.pics.poll() {
            self.mark_dirty();
            changed = true;
        }
        let busy = self.data.agent_busy();
        if busy != self.was_busy {
            self.was_busy = busy;
            ui.mascot.set_state(if busy {
                goblin_ui_kit::MascotState::Thinking
            } else {
                goblin_ui_kit::MascotState::Idle
            });
            changed = true;
        }
        if let Some(t) = &self.toast {
            if now_ms >= t.expires_ms {
                self.toast = None;
                changed = true;
            }
        }
        if let Some(error) = self.data.take_profile_error() {
            self.show_toast(ToastKind::Error, "Profile not changed", &error);
            changed = true;
        }
        // Remember failures too, or an unreadable revision triggers I/O and a redraw every tick.
        let dir = self.data.avatar_dir();
        if dir != self.avatar_dir_seen {
            self.avatar = dir.as_deref().and_then(crate::media::AvatarAssets::load);
            self.avatar_dir_seen = dir;
            changed = true;
        }
        let frame = match (&self.avatar, self.avatar_state()) {
            (Some(a), Some(state)) if !self.reduce_motion => a.frame_index(state, now_ms),
            _ => None,
        };
        if frame != self.avatar_frame_seen {
            self.avatar_frame_seen = frame;
            changed = true;
        }
        // A clip playing in the viewer: show each frame as it arrives; stop at the end.
        if let Some(player) = self.player.as_mut() {
            if let Some(frame) = player.take_frame() {
                self.player_frame = Some(frame);
                self.clip_pos = player.position();
                changed = true;
            }
            if player.finished() {
                self.stop_clip();
                changed = true;
            }
        }
        if let Some(rx) = &self.clip_len {
            if let Ok(secs) = rx.try_recv() {
                self.clip_secs = secs;
                self.clip_len = None;
                changed = true;
            }
        }
        // Scrolling eases to its target.
        let dt = now_ms.saturating_sub(self.last_tick_ms);
        self.last_tick_ms = now_ms;
        if self.ease_scroll(dt) {
            changed = true;
        }
        // A message that has just arrived rises in (not when a different chat is opened).
        let n = self.data.main_chat().len();
        let chat = self.data.active_chat().to_owned();
        if chat != self.chat_seen {
            self.chat_seen = chat;
            self.turns_seen = n;
            self.appear = None;
        } else if n > self.turns_seen {
            // A reply that takes the place of the steps shown is not new there: it does not
            // rise in.
            let handover = self.steps_shown.is_some()
                && self.data.main_chat().last().is_some_and(|t| !t.from_user);
            if !self.reduce_motion && !handover {
                self.appear = Some((now_ms, self.turns_seen));
            }
            self.turns_seen = n;
            changed = true;
        } else if n < self.turns_seen {
            self.turns_seen = n;
        }
        if let Some((start, _)) = self.appear {
            if now_ms.saturating_sub(start) >= APPEAR_MS {
                self.appear = None;
            }
            changed = true;
        }
        // First run: the profile in use is not paired, so offer to pair it, once.
        if !self.welcomed {
            let profiles = self.data.profiles();
            if let Some(active) = profiles.iter().find(|p| p.active) {
                self.welcomed = true;
                if !active.paired
                    && matches!(self.overlay, Overlay::None)
                    && self.stack.is_empty()
                    && !self.keyboard_open
                {
                    self.overlay = Overlay::Welcome;
                    changed = true;
                }
            }
        }
        changed |= self.offer_upgrade();
        // There is no inbox to read: with the app open, what arrived has been seen (which
        // also lets the lights rest).
        if !matches!(self.overlay, Overlay::Upgrade) && self.data.unseen_notices() {
            self.data.mark_notices_seen();
            changed = true;
        }
        // A request that has just appeared (or changed, or gone) is to be drawn.
        let request = self.waiting_request();
        if request != self.request_seen {
            if request.is_none() {
                self.request_left = Some(now_ms);
            }
            self.request_seen = request.clone();
            changed = true;
        }
        // New reply choices: the first one takes focus, so answering is one press of A.
        // (Under a request the first is the one that changes nothing.) They are new when
        // the request is: which of its answers the card offers from frame to frame does
        // not move the focus.
        let pills = Self::pills(request, || self.data.quick_replies()).join("\u{1f}");
        if pills != self.pills_seen {
            self.pills_seen = pills;
            if !self.pills_seen.is_empty() && !self.keyboard_open {
                ui.memory.set(Screen::Chat.key(), 100);
                if self.active() == Screen::Chat {
                    self.focus_request = Some(100);
                }
                changed = true;
            }
        }
        // The usual colour is the agent's own, so it follows the profile served.
        let hermes = self.data.agent_kind() == Some(crate::data::AgentKind::Hermes);
        if hermes != self.theme.hermes {
            self.theme.set_agent(hermes);
            changed = true;
        }
        // Settings changed (here or from the daemon): re-apply size, mode, colours.
        if self.data.settings_rev() != self.settings_seen {
            self.apply_settings();
            changed = true;
        }
        // The panel's slide.
        self.panel_moving = self.panel_anim.tick(now_ms);
        if self.panel_moving {
            changed = true;
        } else if self.panel_closing {
            self.panel_closing = false;
            self.overlay = Overlay::None;
            if let Some(item) = self.panel_then.take() {
                self.run_panel(item);
            }
            changed = true;
        }
        // The sheet was opened before what this profile pinned was known (or the profile
        // changed under it): now it is, and the sheet starts again from that.
        if matches!(self.overlay, Overlay::Commands) || self.controls_over_commands {
            let early = self.data.setting(crate::data::PINNED).is_none();
            if self.sheet.early && !early {
                self.show_commands(self.sheet.tab);
                changed = true;
            }
            self.sheet.early = early;
        }
        // A call runs inside the chat: the avatar grows while it lasts and follows its state.
        // An ending is quiet unless something went wrong.
        if let Some(reason) = self.data.take_call_end() {
            ui.mascot.set_state(goblin_ui_kit::MascotState::Idle);
            match reason.as_str() {
                "local_end" | "remote_stop" | "remote_end" => {}
                "idle_timeout" => self.show_toast(ToastKind::Info, "Call ended", "No one spoke"),
                "overall_timeout" => self.show_toast(
                    ToastKind::Info,
                    "Call ended",
                    "Calls stop after ten minutes",
                ),
                other => self.show_toast(ToastKind::Error, "Call failed", other),
            }
            changed = true;
        } else if let Some(call) = self.data.call() {
            use crate::data::CallPhase;
            let want = match call.phase {
                CallPhase::Connecting | CallPhase::Thinking => goblin_ui_kit::MascotState::Thinking,
                CallPhase::Listening => goblin_ui_kit::MascotState::Listening,
                CallPhase::Speaking => goblin_ui_kit::MascotState::Speaking,
            };
            if ui.mascot.state() != want {
                ui.mascot.set_state(want);
                changed = true;
            }
        }
        let on_call = self.data.call().is_some();
        let grow = if on_call { 1.0 } else { 0.0 };
        if (self.call_avatar.target() - grow).abs() > f32::EPSILON {
            if self.reduce_motion {
                self.call_avatar.snap(grow);
            } else {
                self.call_avatar.set(grow, 320, now_ms);
            }
            changed = true;
        }
        if self.call_avatar.tick(now_ms) {
            changed = true;
        }
        if self.watch_system_volume && now_ms >= self.sysvol_polled_ms + SYSVOL_POLL_MS {
            self.sysvol_polled_ms = now_ms;
            let v = goblin_platform::sysvol::read_nextui();
            if v != self.sysvol {
                // Show the bar on a change (not for the first reading).
                if self.sysvol.is_some() {
                    self.sysvol_hud_until_ms = now_ms + SYSVOL_HUD_MS;
                }
                self.sysvol = v;
                changed = true;
            }
        }
        if self.sysvol_hud_until_ms != 0 && now_ms >= self.sysvol_hud_until_ms {
            self.sysvol_hud_until_ms = 0;
            changed = true;
        }
        if self.data.take_reply_stopped() {
            ui.mascot.set_state(goblin_ui_kit::MascotState::Idle);
            self.show_toast(ToastKind::Info, "Stopped", "");
            changed = true;
        }
        if let Some(why) = self.data.take_setting_error() {
            self.show_toast(ToastKind::Error, "Not saved", &why);
            changed = true;
        }
        if let Some(why) = self.data.take_reply_failed() {
            ui.mascot.set_state(goblin_ui_kit::MascotState::Idle);
            self.show_toast(ToastKind::Error, "Not finished", &why);
            changed = true;
        }
        if self.data.take_note_sent() {
            // The note was as long as a note may be and has gone: the recorder closes, and
            // letting the button go later does nothing more.
            self.talk_button = None;
            if matches!(self.overlay, Overlay::Voice { .. }) {
                self.overlay = Overlay::None;
            }
            ui.mascot.set_state(goblin_ui_kit::MascotState::Thinking);
            self.show_toast(ToastKind::Success, "Voice note sent", "");
            self.autoscroll_bottom(Screen::Chat.key());
            changed = true;
        }
        match self.data.take_self_sent_result() {
            Some(crate::data::NoteEnd::Failed) => {
                // It was on its way and did not arrive: say so, and stop waiting for a reply.
                ui.mascot.set_state(goblin_ui_kit::MascotState::Idle);
                self.show_toast(ToastKind::Error, "Voice note not sent", "Try again");
                changed = true;
            }
            Some(crate::data::NoteEnd::Unknown) => {
                // The daemon went while it was on its way; nothing more will be heard of it.
                ui.mascot.set_state(goblin_ui_kit::MascotState::Idle);
                changed = true;
            }
            Some(crate::data::NoteEnd::Sent) | None => {}
        }
        if self.data.take_note_end() {
            self.messages.attaching = false;
            self.talk_button = None;
            if matches!(self.overlay, Overlay::Voice { .. }) {
                self.overlay = Overlay::None;
            }
            ui.mascot.set_state(goblin_ui_kit::MascotState::Idle);
            self.show_toast(ToastKind::Error, "Recording stopped", "Try again");
            changed = true;
        }
        if let Overlay::Voice { level, .. } = &mut self.overlay {
            // The real microphone level when the provider measures it (smoothed and lifted,
            // since speech peaks are small); a gentle wave otherwise.
            *level = match self.data.mic_level() {
                Some(v) => (*level * 0.5 + (v * 4.0).min(1.0) * 0.5).clamp(0.04, 1.0),
                None => 0.35 + 0.35 * ((now_ms as f32 / 140.0).sin() * 0.5 + 0.5),
            };
            ui.mascot.set_level(*level);
            changed = true;
        }
        // The dots beside a Hermes's steps light in turn: a frame for each step, and none
        // between them.
        if self.steps_shown.is_some() && !self.reduce_motion {
            let dot = now_ms / goblin_ui_kit::widgets::DOT_STEP_MS;
            if dot != self.dots_drawn {
                self.dots_drawn = dot;
                changed = true;
            }
        }
        if changed {
            self.mark_dirty();
        }
        changed
    }

    fn autoscroll_bottom(&mut self, key: u64) {
        let h = self.content_h_of(key);
        self.set_scroll(key, (h).max(0.0));
        // Content height is only known after the next render; finish the scroll there.
        self.pin_bottom = Some(key);
    }

    /// Handles one input event.
    pub fn handle(&mut self, ev: InputEvent, ui: &mut Ui) {
        self.mark_dirty();
        // X repeats only to delete, and only for a press that began on a keyboard: the press
        // that opens one, or a hold that outlives it, deletes nothing, and nowhere else does
        // X repeat. A release always ends it, wherever the screen has gone meanwhile.
        if ev.button == Button::X {
            let typing = self.typing_text();
            match ev.phase {
                Phase::Press => self.x_erasing = typing,
                Phase::Release { .. } => self.x_erasing = false,
                Phase::Repeat => {
                    self.x_erasing &= typing;
                    if !self.x_erasing {
                        return;
                    }
                }
                Phase::Hold => {}
            }
        }
        // A release belongs to the press that opened the microphone, even if the screen
        // or an overlay changed while the button was down.
        if let Some(button) = self.talk_button {
            if ev.released(button) || ev.just_pressed(Button::B) {
                let cancel = !matches!(ev.phase, Phase::Release { was_hold: true });
                self.finish_note(cancel, ui);
                return;
            }
            if ev.held(button) {
                self.overlay = Overlay::Voice {
                    level: 0.0,
                    start_ms: self.talk_start_ms,
                };
                ui.mascot.set_state(goblin_ui_kit::MascotState::Listening);
                return;
            }
        }

        // Keep the destination and draft stable until the attachment is ready.
        if self.messages.attaching {
            if ev.just_pressed(Button::B) {
                self.cancel_attachment();
                ui.mascot.set_state(goblin_ui_kit::MascotState::Idle);
            }
            return;
        }

        // Consume a second press even when the menu has already gone away.
        if self.messages.guarded(ev, self.now_ms) {
            return;
        }
        if matches!(self.overlay, Overlay::None) && self.handle_history(ev) {
            return;
        }
        // Voice buttons still belong to the chat while the menu is open.
        if matches!(self.overlay, Overlay::Messages)
            && matches!(ev.button, Button::R1 | Button::F1 | Button::F2)
            && ev.just_pressed(ev.button)
        {
            self.close_messages();
        }

        // Overlays consume input first.
        if !matches!(self.overlay, Overlay::None) {
            self.handle_overlay(ev, ui);
            return;
        }

        // Talking is on R1 while the chat is in front (and on F1 everywhere, on devices
        // that have one). During a call it mutes instead: there is no voice note mid-call.
        let talk = ev.button == Button::F1
            || (ev.button == Button::R1 && self.active() == Screen::Chat && !self.keyboard_open);
        if let Some(call) = self.data.call() {
            if talk {
                if matches!(ev.phase, Phase::Press) {
                    self.data.call_mute(!call.muted);
                }
                return;
            }
            if ev.just_pressed(Button::B) && call.phase == crate::data::CallPhase::Speaking {
                self.data.call_barge_in();
                return;
            }
        }
        if ev.just_pressed(Button::B)
            && self.messages.audio.is_some()
            && self.active() == Screen::Chat
            && !self.keyboard_open
            && self.waiting_request().is_none()
            && self.data.call().is_none()
        {
            self.remove_audio();
            return;
        }
        if talk {
            if ev.just_pressed(ev.button) && self.talk_button.is_none() {
                // A note begun away from the chat answers no card: none was on screen.
                let seen = self.card_seen.as_deref();
                let seen = seen.filter(|_| self.active() == Screen::Chat);
                let attach = self.messages.has_draft() && self.active() == Screen::Chat;
                let started = if attach {
                    if self.keyboard_open
                        || self.check_messages()
                        || self.data.message_owner().is_none()
                        || self.waiting_request().is_some()
                        || self.request_just_left()
                    {
                        return;
                    }
                    if self.data.agent_kind() != Some(crate::data::AgentKind::Muse) {
                        self.show_toast(ToastKind::Info, "Text reply", "Press X to type");
                        return;
                    }
                    if self.messages.audio.is_some() {
                        return;
                    }
                    self.data.start_attachment()
                } else {
                    self.data.ptt_start(seen)
                };
                match started {
                    Ok(()) => {
                        self.messages.attaching = attach;
                        self.talk_button = Some(ev.button);
                        self.talk_start_ms = self.now_ms;
                    }
                    Err(e) => self.show_toast(ToastKind::Error, "Microphone", &e),
                }
            }
            return;
        }
        if ev.just_pressed(Button::F2)
            && self.data.agent_kind() == Some(crate::data::AgentKind::Hermes)
        {
            // Nothing to call.
            return;
        }
        if ev.just_pressed(Button::F2) {
            if self.data.call().is_some() {
                self.data.call_end();
            } else {
                match self.data.call_start() {
                    // The call lives in the chat, as in the Muse app.
                    Ok(()) => self.show_chat(),
                    Err(e) => self.show_toast(ToastKind::Error, "No call", &e),
                }
            }
            return;
        }

        // Keyboard mode.
        if self.keyboard_open {
            self.handle_keyboard(ev, ui);
            return;
        }

        // B skips a reply being spoken (before it means "back").
        if ev.just_pressed(Button::B) && self.data.speaking() {
            self.data.stop_speaking();
            self.show_toast(ToastKind::Info, "Skipped", "");
            return;
        }

        // Navigation stack / tabs.
        // Menu opens Settings, on the page with the ways out; again, it closes it.
        if ev.just_pressed(Button::Menu) {
            if self.active() == Screen::Settings {
                self.pop();
            } else {
                self.open_settings(ui);
            }
            return;
        }
        if ev.just_pressed(Button::Select) {
            self.open_controls();
            return;
        }
        // A request is waiting in this chat and its answers have the focus: the buttons
        // marked on them (B, A, and Y where an hour is offered) are the answers. (Elsewhere in the chat they keep their meaning,
        // so reading back does not answer anything.)
        let on_answers = ui
            .focus
            .current()
            .is_some_and(|id| (100..110).contains(&id));
        if self.active() == Screen::Chat && on_answers {
            if let Some(item) = self.chat_request() {
                let answer = item
                    .answers
                    .iter()
                    .find(|a| screens::answer_button(&a.id).is_some_and(|b| ev.just_pressed(b)));
                if let Some(answer) = answer {
                    // It counts once exactly these answers have been on screen for a
                    // moment. Until then the press is spent and decides nothing.
                    let since = self
                        .answers_shown
                        .as_ref()
                        .filter(|(shown, _)| *shown == item)
                        .map(|(_, since)| *since);
                    if since.is_some_and(|t| self.now_ms.saturating_sub(t) >= REQUEST_GUARD_MS) {
                        if let Err(e) = self.data.request_decide(&item.id, &answer.id) {
                            self.show_toast(ToastKind::Error, "Not done", &e);
                        }
                        self.mark_dirty();
                    }
                    return;
                }
            }
            // The card has just gone and the replies stand where its answers stood. A
            // press meant for the card is spent: A would send the first reply as the
            // owner's words, and B and Y would do in the chat what they did not mean.
            let answers = [Button::A, Button::B, Button::Y];
            if self.request_just_left() && answers.iter().any(|b| ev.just_pressed(*b)) {
                return;
            }
        }
        if ev.just_pressed(Button::B) {
            if self.stack.is_empty() && self.chat_scrolled_back() {
                // Reading back: B returns to the newest message first.
                let key = Screen::Chat.key();
                let max = self.content_h_of(key).max(0.0);
                self.set_scroll(key, max);
                self.pin_bottom = Some(key);
                self.mark_dirty();
            } else if !self.stack.is_empty() {
                self.pop();
            } else if self.active() == Screen::Chat && self.data.active_chat() != MAIN_CHAT {
                // B in a side chat goes back to the main chat.
                self.open_chat(MAIN_CHAT);
            }
            return;
        }
        // Never activate a draft or suggestion hidden beneath a picture.
        #[cfg(feature = "live-video")]
        if self.video_on_screen && self.active() == Screen::Chat {
            if ev.just_pressed(Button::Left) {
                self.open_panel();
            }
            if ev.just_pressed(Button::X) {
                self.keyboard_open = true;
                self.kb = KeyboardState::default();
            }
            return;
        }
        if ev.just_pressed(Button::L1) && self.active() == Screen::Chat {
            self.move_message(true, false);
            return;
        }
        // Settings has pages of its own on the same keys.
        if self.active() == Screen::Settings {
            let all = screens::SettingsTab::ALL;
            let at = all
                .iter()
                .position(|t| *t == self.settings_tab)
                .unwrap_or(0);
            let to = if ev.pressed(Button::L1) {
                at.checked_sub(1)
            } else if ev.pressed(Button::R1) {
                (at + 1 < all.len()).then_some(at + 1)
            } else {
                None
            };
            if let Some(to) = to {
                self.show_settings_tab(ui, all[to]);
                return;
            }
        }

        // D-pad: move focus; when there is nothing to focus that way, scroll instead (reading
        // back through a conversation, or a screen with no focusable rows).
        for dir in [Button::Up, Button::Down, Button::Left, Button::Right] {
            if ev.pressed(dir) {
                // In Settings, left and right change the focused row's value.
                if self.active() == Screen::Settings && matches!(dir, Button::Left | Button::Right)
                {
                    // One change for one press: a held button would flip a switch back and
                    // forth and leave it wherever it was when let go.
                    if ev.just_pressed(dir) {
                        if let Some(id) = ui.focus.current() {
                            self.adjust_setting(id, if dir == Button::Left { -1 } else { 1 });
                        }
                    }
                    return;
                }
                let pills = 100..100 + self.answer_pills().len() as u64;
                let current = ui.focus.current();
                let moved = if self.active() == Screen::Chat
                    && matches!(dir, Button::Left | Button::Right)
                    && current.is_some_and(|id| id == 1 || pills.contains(&id))
                {
                    // The wide composer overlaps every pill. Horizontal navigation stays
                    // within the reply row; Up and Down move between the two rows.
                    let target = current
                        .and_then(|id| match dir {
                            Button::Left => id.checked_sub(1),
                            Button::Right => id.checked_add(1),
                            _ => None,
                        })
                        .filter(|id| pills.contains(id) && ui.focus.contains(*id));
                    if let Some(id) = target {
                        ui.focus.set(id);
                    }
                    target.is_some()
                } else {
                    ui.focus.move_focus(dir)
                };
                if !moved && dir == Button::Up && self.move_message(true, false) {
                    return;
                }
                // Left with nothing further left: the chats.
                if !moved && dir == Button::Left && self.active() == Screen::Chat {
                    self.open_panel();
                    return;
                }
                if !moved && matches!(dir, Button::Up | Button::Down) {
                    let step = self.theme.metrics.row * 2.0;
                    self.scroll_by(if dir == Button::Up { -step } else { step });
                }
                return;
            }
        }
        // Page up/down.
        if ev.pressed(Button::L2) {
            if !self.move_message(true, true) {
                self.page(ui, -1);
            }
            return;
        }
        if ev.pressed(Button::R2) {
            self.page(ui, 1);
            return;
        }

        // What a Hermes can be told in one press. While a request waits its answers come
        // first, and Y may be one of them.
        if ev.just_pressed(Button::Y)
            && self.active() == Screen::Chat
            && self.chat_request().is_none()
            && self.data.agent_kind() == Some(crate::data::AgentKind::Hermes)
        {
            self.open_commands();
            return;
        }
        // Composer / quick replies.
        if ev.just_pressed(Button::X) && self.active() == Screen::Chat {
            self.keyboard_open = true;
            self.kb = KeyboardState::default();
            return;
        }
        // Send.
        if ev.just_pressed(Button::Start)
            && self.active() == Screen::Chat
            && !self.composer.is_empty()
        {
            self.send_composer(ui);
            return;
        }

        // Activate focused item.
        if ev.just_pressed(Button::A) {
            self.activate(ui.focus.current(), ui);
        }
    }

    /// The request waiting in the chat that is open, if there is one, as the daemon lists
    /// it: something the agent wants to install or run, a setting it asks to have changed,
    /// a question.
    fn waiting_request(&self) -> Option<goblin_ipc::types::RequestView> {
        let open = self.data.active_chat().to_owned();
        self.data.requests().into_iter().find(|r| r.chat == open)
    }

    /// Whether the request that waited in the open chat has gone within the last moment:
    /// gone from what the daemon lists and not yet from the screen (no tick since), or
    /// gone from the screen less than a moment ago.
    fn request_just_left(&self) -> bool {
        if self.waiting_request().is_some() {
            return false;
        }
        self.request_seen.is_some()
            || self
                .request_left
                .is_some_and(|at| self.now_ms.saturating_sub(at) < REQUEST_GUARD_MS)
    }

    /// That request with the answers this screen offers for it. The owner gives leave only
    /// for what the card showed them whole, so the answers follow the card as the last
    /// frame drew it: an approval that did not fit, or has not been drawn yet, can only be
    /// refused. This is the one place the app takes a request's answers from.
    fn chat_request(&self) -> Option<goblin_ipc::types::RequestView> {
        let mut request = self.waiting_request()?;
        let card = self
            .card_shown
            .as_ref()
            .filter(|(shown, _)| *shown == request)
            .map(|(_, card)| card);
        request.answers = screens::answers_offered(&request, card);
        Some(request)
    }

    /// The card of the request waiting in the open chat, as the last frame drew it.
    pub fn request_card(&self) -> Option<screens::CardLayout> {
        self.card_shown.as_ref().map(|(_, card)| *card)
    }

    /// The buttons over the composer: the answers to a waiting request, or else the replies
    /// Muse suggested. Muse's suggestions never stand in for an answer to a request.
    fn answer_pills(&self) -> Vec<String> {
        Self::pills(self.chat_request(), || {
            if self.messages.has_draft() {
                Vec::new()
            } else {
                self.data.quick_replies()
            }
        })
    }

    /// The words on the buttons over the composer: a request's answers, or else `replies`.
    fn pills(
        request: Option<goblin_ipc::types::RequestView>,
        replies: impl FnOnce() -> Vec<String>,
    ) -> Vec<String> {
        match request {
            Some(r) => r.answers.into_iter().map(|a| a.label).collect(),
            None => replies(),
        }
    }

    /// Lists the buttons for where the owner is. They are not on screen otherwise.
    fn open_controls(&mut self) {
        let was = self.overlay;
        self.controls_over_list = match was {
            Overlay::Panel { focus } => Some(focus),
            _ => None,
        };
        self.controls_over_commands = matches!(was, Overlay::Commands);
        let panel = self.controls_over_list.is_some();
        self.controls = if panel {
            vec![
                (Button::A, "Open"),
                (Button::Right, "Open"),
                (Button::X, "New chat"),
                (Button::Start, "Rename"),
                (Button::Y, "Forget"),
                (Button::B, "Close"),
            ]
        } else {
            // A button listed without words shares the words of the one after it (L2 with
            // R2, L1 with R1).
            let hints = self.hints_for(self.active());
            let items = hints.items();
            items
                .iter()
                .enumerate()
                .map(|(i, h)| {
                    let label = if h.label.is_empty() {
                        items.get(i + 1).map_or("", |n| n.label)
                    } else {
                        h.label
                    };
                    (h.button, label)
                })
                .collect()
        };
        if !panel {
            self.panel_anim.snap(0.0);
        }
        self.overlay = Overlay::Controls;
        self.mark_dirty();
    }

    /// Whether the strip of button hints is drawn: only with the keyboard, and under the
    /// sheets and dialogs whose buttons would otherwise have to be guessed.
    fn hint_bar_shown(&self) -> bool {
        self.keyboard_open
            || matches!(
                self.overlay,
                Overlay::Confirm { .. }
                    | Overlay::Profile { .. }
                    | Overlay::Build { .. }
                    | Overlay::Pairing
                    | Overlay::Provider { .. }
                    | Overlay::Commands
                    | Overlay::Welcome
                    | Overlay::Viewer { .. }
            )
    }

    /// The height kept free for the hint strip: it takes room only with the keyboard.
    fn bar_h(&self) -> f32 {
        if self.keyboard_open {
            self.theme.metrics.hintbar
        } else {
            0.0
        }
    }

    /// Whether the owner has asked to leave the app.
    pub fn wants_quit(&self) -> bool {
        self.quit
    }

    /// Whether Settings is in front.
    pub fn in_settings(&self) -> bool {
        self.active() == Screen::Settings
    }

    /// Opens Settings on its first page, where the ways out are.
    fn open_settings(&mut self, ui: &mut Ui) {
        self.push(Screen::Settings);
        self.show_settings_tab(ui, screens::SettingsTab::ALL[0]);
    }

    /// Goes back to the launcher: with the agent still connected, or with nothing left
    /// running. Either way a microphone is never left open without its screen.
    fn leave(&mut self, disconnect: bool) {
        self.data.call_end();
        let _ = self.data.ptt_stop(true);
        if disconnect {
            self.data.shutdown_daemon();
        }
        self.quit = true;
        self.mark_dirty();
    }

    /// Shows a page of Settings from its top, with its first row focused.
    fn show_settings_tab(&mut self, ui: &mut Ui, tab: screens::SettingsTab) {
        let key = Screen::Settings.key();
        self.settings_tab = tab;
        self.set_scroll(key, 0.0);
        ui.memory.clear(key);
        ui.focus.begin(None);
        self.mark_dirty();
    }

    /// L2 / R2: most of a screenful, so a line of context stays.
    fn page(&mut self, ui: &mut Ui, dir: i32) {
        let _ = ui;
        let step = (self.body_h * 0.8).max(self.theme.metrics.row * 4.0);
        self.scroll_by(step * dir as f32);
    }

    /// Stops the clip in the viewer and goes back to its poster.
    fn stop_clip(&mut self) {
        self.player = None;
        self.player_frame = None;
        self.clip_paused = None;
        self.clip_pos = 0.0;
        self.clip_len = None;
        self.clip_secs = None;
    }

    fn scroll_by(&mut self, delta: f32) {
        let key = self.active().key();
        let max = self.content_h_of(key).max(0.0);
        let next = (self.scroll_of(key) + delta).clamp(0.0, max);
        self.set_scroll(key, next);
        // The owner is scrolling: stop bringing the focused item into view.
        self.focus_settling = false;
        // Scrolling up releases the pin; reaching the end again restores it.
        self.pin_bottom = (next >= max).then_some(key);
        self.mark_dirty();
    }

    fn finish_note(&mut self, cancel: bool, ui: &mut Ui) {
        self.talk_button = None;
        if matches!(self.overlay, Overlay::Voice { .. }) {
            self.overlay = Overlay::None;
        }
        ui.mascot.set_state(goblin_ui_kit::MascotState::Idle);
        if self.messages.attaching {
            let result = self.data.ptt_stop(cancel);
            self.messages.attaching = !cancel && result.is_ok();
            if result.is_err() {
                self.show_toast(ToastKind::Error, "Recording failed", "Draft kept");
            }
            return;
        }
        match self.data.ptt_stop(cancel) {
            Ok(()) if !cancel => {
                ui.mascot.set_state(goblin_ui_kit::MascotState::Thinking);
                self.show_toast(ToastKind::Success, "Voice note sent", "");
            }
            Ok(()) => {}
            Err(e) => self.show_toast(ToastKind::Error, "Not sent", &e),
        }
    }

    fn handle_overlay(&mut self, ev: InputEvent, ui: &mut Ui) {
        match self.overlay {
            Overlay::Voice { .. } => {
                // Note releases are handled by the button that opened the microphone.
                if ev.just_pressed(Button::B) {
                    let _ = self.data.ptt_stop(true);
                    self.overlay = Overlay::None;
                    ui.mascot.set_state(goblin_ui_kit::MascotState::Idle);
                }
            }
            Overlay::Confirm {
                focus,
                danger,
                title,
                message,
                confirm,
                then,
            } => {
                let mut focus = focus;
                if ev.pressed(Button::Left) {
                    focus = 0;
                }
                if ev.pressed(Button::Right) {
                    focus = 1;
                }
                if ev.just_pressed(Button::B) {
                    self.overlay = Overlay::None;
                    return;
                }
                if ev.just_pressed(Button::A) {
                    self.overlay = Overlay::None;
                    if focus == 1 {
                        match then {
                            ConfirmAction::ForgetChat => {
                                let id = self.forget_chat.take().filter(|id| {
                                    self.data.side_chats().iter().any(|c| &c.id == id)
                                });
                                if let Some(id) = id {
                                    if self.data.active_chat() == id {
                                        self.open_chat(MAIN_CHAT);
                                    }
                                    match self.data.forget_side_chat(&id) {
                                        Ok(()) => {
                                            self.show_toast(ToastKind::Info, "Chat forgotten", "")
                                        }
                                        Err(e) => {
                                            self.show_toast(ToastKind::Error, "Not forgotten", &e)
                                        }
                                    }
                                }
                            }
                            ConfirmAction::Nothing => {}
                        }
                    }
                    return;
                }
                self.overlay = Overlay::Confirm {
                    focus,
                    danger,
                    title,
                    message,
                    confirm,
                    then,
                };
            }
            Overlay::Profile { focus, armed } => self.handle_profile_sheet(ev, focus, armed),
            Overlay::Build { focus, armed } => self.handle_build_sheet(ev, focus, armed),
            Overlay::Controls => {
                if matches!(ev.phase, Phase::Press) {
                    // Only the list of buttons goes away: the chat list or the command sheet
                    // it was opened over stays, on the row it was on.
                    self.overlay = match self.controls_over_list.take() {
                        Some(focus) => Overlay::Panel { focus },
                        None if std::mem::take(&mut self.controls_over_commands) => {
                            Overlay::Commands
                        }
                        None => Overlay::None,
                    };
                    self.mark_dirty();
                    // The press does what the list said it does, so the owner does not
                    // press twice. It goes through the usual path, so its hold and release
                    // follow it there. Select only puts the list away.
                    if ev.button != Button::Select {
                        self.handle(ev, ui);
                    }
                }
            }
            Overlay::Messages => self.handle_messages(ev, ui),
            Overlay::Upgrade => self.handle_upgrade(ev),
            Overlay::Welcome => {
                if ev.just_pressed(Button::B) {
                    self.overlay = Overlay::None;
                } else if ev.just_pressed(Button::A) {
                    self.overlay = Overlay::None;
                    let active = self.data.profiles().into_iter().find(|p| p.active);
                    if let Some(profile) = active {
                        self.sheet_profile = profile.name;
                        self.overlay = Overlay::Provider { focus: 0 };
                    }
                }
                self.mark_dirty();
            }
            Overlay::Provider { focus } => {
                if ev.just_pressed(Button::B) {
                    self.overlay = Overlay::None;
                } else if ev.pressed(Button::Left) || ev.pressed(Button::Right) {
                    let focus = if ev.pressed(Button::Left) { 0 } else { 1 };
                    self.overlay = Overlay::Provider { focus };
                } else if ev.just_pressed(Button::A) {
                    self.overlay = Overlay::None;
                    let name = self.sheet_profile.clone();
                    match self.data.pair_start(&name, focus == 1) {
                        Ok(()) => self.overlay = Overlay::Pairing,
                        Err(e) => self.show_toast(ToastKind::Error, "Not done", &e),
                    }
                }
                self.mark_dirty();
            }
            Overlay::Commands => self.handle_commands(ev, ui),
            Overlay::Pairing => {
                let pairing = self.data.pairing();
                let ended = pairing.as_ref().map_or(true, |p| p.step.ended());
                let retry = pairing.as_ref().is_some_and(|p| {
                    matches!(
                        p.step,
                        crate::data::PairStep::Failed | crate::data::PairStep::TimedOut
                    )
                });
                if retry && ev.just_pressed(Button::A) {
                    if let Some(pairing) = pairing {
                        if let Err(e) = self.data.pair_start(&pairing.profile, pairing.hermes) {
                            self.show_toast(ToastKind::Error, "Not done", &e);
                        }
                    }
                    self.mark_dirty();
                } else if ev.just_pressed(Button::B) || (ended && ev.just_pressed(Button::A)) {
                    if !ended {
                        self.data.pair_cancel();
                    }
                    self.data.pairing_seen();
                    self.overlay = Overlay::None;
                }
            }
            Overlay::Viewer { index } => {
                let n = self.viewer_items.len().max(1);
                let step = if ev.pressed(Button::Left) {
                    Some(n - 1)
                } else if ev.pressed(Button::Right) {
                    Some(1)
                } else {
                    None
                };
                if let Some(step) = step {
                    self.stop_clip();
                    self.overlay = Overlay::Viewer {
                        index: (index + step) % n,
                    };
                    return;
                }
                if ev.just_pressed(Button::B) {
                    // B stops a playing or paused clip first, then closes.
                    if self.player.is_some() || self.clip_paused.is_some() {
                        self.stop_clip();
                    } else {
                        self.overlay = Overlay::None;
                    }
                    return;
                }
                if ev.just_pressed(Button::A) {
                    let clip = self.viewer_items.get(index).and_then(|m| m.video.clone());
                    if let Some(player) = self.player.take() {
                        // Pause: the frame on screen stays, and A goes on from here.
                        self.clip_paused = Some(player.position());
                    } else if let Some(path) = clip {
                        let from = self.clip_paused.take().unwrap_or(0.0);
                        if from == 0.0 {
                            // The clip's length, for the progress line (read off this thread).
                            let (tx, rx) = std::sync::mpsc::channel();
                            let probe = path.clone();
                            std::thread::spawn(move || {
                                let _ = tx.send(crate::media::clip_seconds(&probe));
                            });
                            self.clip_len = Some(rx);
                            self.clip_secs = None;
                        }
                        self.clip_pos = from;
                        match crate::media::ClipPlayer::start(&path, from) {
                            Ok(p) => self.player = Some(p),
                            Err(e) => self.show_toast(ToastKind::Error, "Can't play", &e),
                        }
                    }
                }
            }
            Overlay::Panel { focus } => {
                if self.panel_closing {
                    return; // already on its way out
                }
                let items = self.panel_items();
                let len = items.len().max(1);
                let mut focus = focus.min(len - 1);
                // Up and down wrap, so the far end is one press away.
                if ev.pressed(Button::Up) {
                    focus = (focus + len - 1) % len;
                }
                if ev.pressed(Button::Down) {
                    focus = (focus + 1) % len;
                }
                if ev.just_pressed(Button::Y) {
                    // Y on a side chat forgets it (after a confirmation); elsewhere it closes.
                    if let Some(PanelItem::Side(i)) = items.get(focus) {
                        self.forget_chat = self.data.side_chats().get(*i).map(|c| c.id.clone());
                        self.panel_anim.snap(0.0);
                        self.overlay = Overlay::Confirm {
                            title: "Forget this chat?",
                            message: if self.data.agent_kind()
                                == Some(crate::data::AgentKind::Hermes)
                            {
                                "Hermes keeps the conversation."
                            } else {
                                "Muse keeps the conversation."
                            },
                            confirm: "Forget",
                            danger: true,
                            focus: 0,
                            then: ConfirmAction::ForgetChat,
                        };
                        return;
                    }
                    self.close_panel(None);
                    return;
                }
                if ev.just_pressed(Button::Select) {
                    self.open_controls();
                    return;
                }
                if ev.just_pressed(Button::Start) {
                    // Start on a side chat renames it: the chat opens with the keyboard
                    // holding its title.
                    if let Some(PanelItem::Side(i)) = items.get(focus) {
                        if let Some(c) = self.data.side_chats().get(*i) {
                            let (id, title) = (c.id.clone(), c.title.clone());
                            self.panel_anim.snap(0.0);
                            self.overlay = Overlay::None;
                            self.open_chat(&id);
                            let draft = std::mem::replace(&mut self.composer, title);
                            self.renaming = Some((RenameTarget::Chat(id), draft));
                            self.keyboard_open = true;
                            self.kb = KeyboardState::default();
                            self.mark_dirty();
                        }
                    }
                    return;
                }
                if ev.just_pressed(Button::B) || ev.just_pressed(Button::Menu) {
                    self.close_panel(None);
                    return;
                }
                if ev.just_pressed(Button::X) {
                    self.close_panel(Some(PanelItem::NewChat));
                    return;
                }
                // Right leaves the list the way it was entered, into the chat selected.
                if ev.just_pressed(Button::A) || ev.just_pressed(Button::Right) {
                    if let Some(item) = items.get(focus) {
                        self.close_panel(Some(*item));
                    }
                    return;
                }
                self.overlay = Overlay::Panel { focus };
            }
            Overlay::None => {}
        }
    }

    /// The chat list's rows, top to bottom: the main chat, "New chat", then the side chats.
    fn panel_items(&self) -> Vec<PanelItem> {
        let mut v = vec![PanelItem::Main, PanelItem::NewChat];
        v.extend((0..self.data.side_chats().len()).map(PanelItem::Side));
        v
    }

    /// Slides the list of chats in, with the chat the owner is in selected, so that Right
    /// alone goes back to it.
    fn open_panel(&mut self) {
        let items = self.panel_items();
        let active_chat = self.data.active_chat().to_owned();
        let on_side = self
            .data
            .side_chats()
            .iter()
            .position(|c| c.id == active_chat);
        let want = match on_side {
            Some(i) if self.active() == Screen::Chat => PanelItem::Side(i),
            _ => PanelItem::Main,
        };
        let focus = items.iter().position(|i| *i == want).unwrap_or(0);
        self.overlay = Overlay::Panel { focus };
        self.panel_closing = false;
        self.panel_then = None;
        if self.reduce_motion {
            self.panel_anim.snap(1.0);
        } else {
            self.panel_anim.set(1.0, PANEL_IN_MS, self.now_ms);
        }
        self.mark_dirty();
    }

    /// Slides the panel out, then runs `then`.
    fn close_panel(&mut self, then: Option<PanelItem>) {
        self.panel_chat = match then {
            Some(PanelItem::Side(i)) => self.data.side_chats().get(i).map(|c| c.id.clone()),
            _ => None,
        };
        self.panel_then = then;
        self.panel_closing = true;
        if self.reduce_motion {
            self.panel_anim.snap(0.0);
        } else {
            self.panel_anim.set(0.0, PANEL_OUT_MS, self.now_ms);
        }
        self.mark_dirty();
    }

    fn run_panel(&mut self, item: PanelItem) {
        match item {
            PanelItem::Main => self.open_chat(MAIN_CHAT),
            PanelItem::NewChat => {
                if let Err(e) = self.data.new_side_chat() {
                    self.show_toast(ToastKind::Error, "No side chat", &e);
                } else {
                    self.show_chat();
                    self.show_toast(ToastKind::Info, "New side chat", "");
                }
            }
            PanelItem::Side(_) => {
                if let Some(id) = self
                    .panel_chat
                    .take()
                    .filter(|id| self.data.side_chats().iter().any(|c| &c.id == id))
                {
                    self.open_chat(&id);
                }
            }
        }
        self.mark_dirty();
    }

    /// Keyboard: A types the focused key; the rest are direct buttons, so common actions never
    /// need a trip across the grid. X backspace · Y space · L1 shift · R1 symbols · Start send
    /// · B close (the draft is kept).
    fn handle_keyboard(&mut self, ev: InputEvent, ui: &mut Ui) {
        if ev.just_pressed(Button::B) {
            // Out of the cursor, or out of a clear asked for, before out of the keyboard.
            if self.kb.leave_mode() {
                return;
            }
            self.keyboard_open = false;
            self.x_erasing = false;
            if let Some((_, draft)) = self.renaming.take() {
                self.composer = draft; // renaming cancelled: the message draft comes back
            }
            return;
        }
        if ev.just_pressed(Button::Start) {
            self.x_erasing = false;
            // A clear asked for is called off; it never also sends or saves.
            if self.kb.clear_armed {
                self.kb.clear_armed = false;
                return;
            }
            if let Some((target, draft)) = self.renaming.clone() {
                let renamed = match &target {
                    RenameTarget::Chat(id) => {
                        // The new title (1 to 60 characters); an empty one keeps the
                        // keyboard up.
                        let title: String = self.composer.trim().chars().take(60).collect();
                        if title.is_empty() {
                            return;
                        }
                        self.data.rename_side_chat(id, &title)
                    }
                    RenameTarget::Profile(name) => match profile_name_from(&self.composer) {
                        Ok(new_name) if new_name == *name => Ok(()),
                        Ok(new_name) => self.data.rename_profile(name, &new_name).map(|()| {
                            self.show_toast(ToastKind::Info, "Profile renamed", &new_name);
                        }),
                        Err(rule) => Err(rule.to_owned()),
                    },
                };
                match renamed {
                    Ok(()) => {
                        self.renaming = None;
                        self.composer = draft;
                        self.keyboard_open = false;
                        self.kb.leave_mode();
                        if matches!(target, RenameTarget::Profile(_)) {
                            // Back to the profiles, where the new name shows.
                            self.push(Screen::Settings);
                        }
                    }
                    Err(e) => self.show_toast(ToastKind::Error, "Not renamed", &e),
                }
                return;
            }
            self.keyboard_open = false;
            self.kb.leave_mode();
            self.send_composer(ui);
            return;
        }
        let had_text = !self.composer.is_empty();
        type_key(&mut self.kb, &mut self.composer, ev);
        // The last deletion or a confirmed clear ends a text-only reply. A recording
        // still needs its original recipient, even while the field is empty.
        if had_text
            && self.renaming.is_none()
            && self.composer.is_empty()
            && self.messages.audio.is_none()
            && !self.messages.attaching
        {
            self.clear_reply();
            self.upgrade_draft = None;
        }
    }

    /// Whether the buttons are typing into a text: the keyboard under the chat, or the
    /// search of the command sheet.
    fn typing_text(&self) -> bool {
        match self.overlay {
            Overlay::None => self.keyboard_open,
            Overlay::Commands => self.sheet.typing,
            _ => false,
        }
    }

    /// The buttons while the keyboard is up, by the mode it is in.
    fn keyboard_hints(&self, send: &'static str) -> Hints {
        if self.kb.clear_armed {
            return Hints::new()
                .add(Button::L2, "Clear field")
                .add(Button::B, "Keep");
        }
        if self.kb.editing {
            return Hints::new()
                .add(Button::Left, "Move")
                .add(Button::X, "Delete")
                .add(Button::A, "Keys")
                .add(Button::L2, "Clear")
                .add(Button::Start, send);
        }
        // Advertise cursor movement next to the field, before the hint bar runs out of room.
        let hints = Hints::new().add(Button::A, "Type").add(Button::X, "Delete");
        let hints = if self.kb.row == 0 {
            hints.add(Button::Select, "Cursor")
        } else {
            hints
                .add(Button::Y, "Space")
                .add(Button::L1, "Shift")
                .add(Button::R1, "Symbols")
        };
        hints.add(Button::Start, send).add(Button::B, "Close")
    }

    /// Opens the command sheet. While a reply is under way, stopping it is what is most
    /// likely wanted: first.
    fn open_commands(&mut self) {
        self.sheet = commands::Sheet::open(
            self.data.can_stop_reply(),
            self.data.hermes_commands(),
            &self.pins(),
        );
        self.sheet.early = self.data.setting(crate::data::PINNED).is_none();
        self.overlay = Overlay::Commands;
        self.mark_dirty();
    }

    /// The commands and skills pinned in this profile, in order: our own few until the owner
    /// changes what is pinned.
    fn pins(&self) -> Vec<String> {
        self.data
            .setting(crate::data::PINNED)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_else(|| {
                let few = commands::COMMON.iter();
                few.map(|(_, name)| (*name).to_owned()).collect()
            })
    }

    /// The command sheet's rows, and whether they are Hermes's.
    fn command_rows(&self) -> (Vec<commands::Row>, bool) {
        self.sheet.rows(self.data.hermes_commands(), &self.pins())
    }

    /// Pins the command, or unpins it.
    fn toggle_pin(&mut self, command: &commands::Command) {
        // Not known yet (a profile was just switched to): a change would be made to our own
        // few and lose what this profile had.
        if self.data.setting(crate::data::PINNED).is_none() {
            return;
        }
        let name = command.text.trim_start_matches('/');
        let pins = self.sheet.toggled(&self.pins(), name);
        if let Err(e) = self.data.set_setting(crate::data::PINNED, pins.into()) {
            self.show_toast(ToastKind::Error, "Not saved", &e);
        }
    }

    /// The command sheet: Up and Down move, L2 and R2 a page, L1 and R1 change tab, X finds,
    /// Y pins and unpins, A sends what is chosen and Start adds words to it first. B clears
    /// what was found, then closes. Our own few (Hermes has not said what it offers) take
    /// only A, B, Y (which closes) and moving.
    fn handle_commands(&mut self, ev: InputEvent, ui: &mut Ui) {
        self.mark_dirty();
        if self.sheet.typing {
            let leave = ev.just_pressed(Button::B) || ev.just_pressed(Button::Start);
            if leave && (self.kb.clear_armed || (self.kb.editing && ev.just_pressed(Button::B))) {
                // Out of the cursor, or out of a clear asked for, before out of the search.
                self.kb.leave_mode();
            } else if leave {
                self.sheet.typing = false;
                self.x_erasing = false;
                self.kb.leave_mode();
            } else {
                let before = self.sheet.filter.clone();
                type_key(&mut self.kb, &mut self.sheet.filter, ev);
                if self.sheet.filter != before {
                    self.restart_commands();
                }
            }
            return;
        }
        let (rows, native) = self.command_rows();
        self.sheet.settle(&rows);
        let page = self.sheet.page.max(1) as isize;
        if ev.pressed(Button::Up) || ev.pressed(Button::Down) {
            self.sheet.next(&rows, ev.button == Button::Up);
        } else if ev.pressed(Button::L2) || ev.pressed(Button::R2) {
            let by = if ev.button == Button::L2 { -page } else { page };
            self.sheet.step(&rows, by);
        } else if ev.just_pressed(Button::B) && native && !self.sheet.filter.is_empty() {
            self.sheet.filter.clear();
            self.restart_commands();
        } else if ev.just_pressed(Button::B) || (!native && ev.just_pressed(Button::Y)) {
            self.overlay = Overlay::None;
        } else if ev.just_pressed(Button::Y) {
            if let Some(commands::Row::Command(c)) = rows.get(self.sheet.focus) {
                self.toggle_pin(c);
            }
        } else if ev.just_pressed(Button::Select) {
            self.open_controls();
        } else if ev.just_pressed(Button::A) || (native && ev.just_pressed(Button::Start)) {
            let add_text = ev.button == Button::Start;
            self.run_command(rows.get(self.sheet.focus), add_text, ui);
        } else if native && (ev.just_pressed(Button::L1) || ev.just_pressed(Button::R1)) {
            if let Some(tab) = self.sheet.beside(ev.button == Button::L1) {
                self.show_commands(tab);
            }
        } else if native && ev.just_pressed(Button::X) {
            // Finding is for what is not pinned: it looks through every command.
            if self.sheet.tab == commands::Tab::Pinned {
                self.show_commands(commands::Tab::Commands);
            }
            self.sheet.typing = true;
            self.kb = KeyboardState::default();
        }
    }

    /// The command sheet on another of its tabs.
    fn show_commands(&mut self, tab: commands::Tab) {
        let pins = self.pins();
        self.sheet.show(tab, self.data.hermes_commands(), &pins);
    }

    /// The command sheet back on its first row: what it lists has changed.
    fn restart_commands(&mut self) {
        let (rows, _) = self.command_rows();
        self.sheet.restart(&rows);
    }

    /// A row of the command sheet pressed: Stop stops the reply; a command is sent as the
    /// owner's message, or put in the composer for words to be added after it (`add_text`,
    /// or a command that does nothing without them). While Hermes replies, it decides
    /// what to do with a command, as it does with one typed.
    fn run_command(&mut self, row: Option<&commands::Row>, add_text: bool, ui: &mut Ui) {
        match row {
            Some(commands::Row::Stop) if !add_text => {
                self.overlay = Overlay::None;
                if let Err(e) = self.data.stop_reply() {
                    self.show_toast(ToastKind::Error, "Not stopped", &e);
                }
            }
            Some(commands::Row::Command(c)) => {
                self.overlay = Overlay::None;
                if add_text || c.needs_text {
                    // A draft becomes the words after the command, so nothing typed is lost.
                    let draft = std::mem::take(&mut self.composer);
                    self.composer = format!("{} {}", c.text, draft.trim_start());
                    self.keyboard_open = true;
                    self.kb = KeyboardState::default();
                } else {
                    self.send_text(&c.text, ui);
                }
            }
            _ => {}
        }
    }

    fn send_composer(&mut self, ui: &mut Ui) {
        if !self.can_send_message_draft() {
            return;
        }
        if self.discard_stale_upgrade_draft() || self.composer.trim().is_empty() {
            return;
        }
        if self.upgrade_draft.is_some()
            && (self.data.active_chat() != MAIN_CHAT || self.waiting_request().is_some())
        {
            return;
        }
        let text = std::mem::take(&mut self.composer);
        let sent = if let Some(note) = &self.messages.audio {
            let result = self.data.send_attachment(note, &text);
            if result.is_ok() {
                self.messages.audio = None;
            }
            self.finish_send(result, ui)
        } else if let Some((key, epoch)) = &self.upgrade_draft {
            let result = self.data.send_update(&text, key, *epoch);
            self.finish_send(result, ui)
        } else {
            self.send_text(&text, ui)
        };
        if sent {
            self.clear_reply();
            self.upgrade_draft = None;
        } else {
            self.composer = text; // keep what the user typed so they can retry
        }
    }

    /// Sends `text` to the main chat; returns false (after a toast) when it could not be sent.
    fn send_text(&mut self, text: &str, ui: &mut Ui) -> bool {
        let request = self
            .card_seen
            .as_deref()
            .filter(|_| !self.messages.has_draft());
        let result = self.data.send_user(text, request);
        self.finish_send(result, ui)
    }

    fn finish_send(&mut self, result: Result<(), String>, ui: &mut Ui) -> bool {
        match result {
            Ok(()) => {
                ui.mascot.set_state(goblin_ui_kit::MascotState::Thinking);
                self.autoscroll_bottom(Screen::Chat.key());
                true
            }
            Err(e) => {
                self.show_toast(ToastKind::Error, "Not sent", &e);
                false
            }
        }
    }

    fn activate(&mut self, focused: Option<FocusId>, ui: &mut Ui) {
        let screen = self.active();
        match screen {
            Screen::Chat => {
                // Focused quick-reply chip (ids 100+) sends it.
                if let Some(id) = focused {
                    if id >= screens::MEDIA_FOCUS_BASE {
                        // A picture or clip: open it full screen.
                        self.viewer_items = self
                            .data
                            .main_chat()
                            .iter()
                            .flat_map(|t| t.media.iter().cloned())
                            .collect();
                        let index = (id - screens::MEDIA_FOCUS_BASE) as usize;
                        if index < self.viewer_items.len() {
                            self.overlay = Overlay::Viewer { index };
                        }
                        return;
                    }
                    let pills = self.answer_pills();
                    if (100..100 + pills.len() as u64).contains(&id) {
                        if self.chat_request().is_some() {
                            // Answered by B and A where input is handled, not from here.
                            return;
                        }
                        let text = pills[(id - 100) as usize].clone();
                        self.send_text(&text, ui);
                    } else if id == 1 && !self.messages.has_draft() {
                        self.kb = KeyboardState::default();
                        self.keyboard_open = true;
                    }
                }
            }
            Screen::Settings => self.activate_settings(focused, ui),
        }
    }

    /// The sheet for something Muse built. One that is waiting: install it or turn it down.
    /// One that is installed: remove it, on a second press. What is offered is what the
    /// last frame's sheet offered for this very item: Install only where it showed all
    /// of it, and nothing before the sheet is on the screen.
    fn handle_build_sheet(&mut self, ev: InputEvent, focus: usize, armed: bool) {
        let Some(item) = self
            .data
            .builds()
            .into_iter()
            .find(|b| b.name == self.sheet_build)
        else {
            self.overlay = Overlay::None;
            return;
        };
        if ev.just_pressed(Button::B) {
            self.overlay = Overlay::None;
            return;
        }
        let Some(whole) = self
            .sheet_shown
            .as_ref()
            .filter(|(shown, _)| *shown == item)
            .map(|(_, whole)| *whole)
        else {
            return;
        };
        let actions = build_actions(&item, whole);
        let mut at = focus.min(actions.len() - 1);
        if ev.pressed(Button::Up) && at > 0 {
            at -= 1;
        }
        if ev.pressed(Button::Down) && at + 1 < actions.len() {
            at += 1;
        }
        if !ev.just_pressed(Button::A) {
            self.overlay = Overlay::Build {
                focus: at,
                armed: armed && at == focus,
            };
            return;
        }
        let result = match actions[at].0 {
            "Remove" if !armed => {
                self.overlay = Overlay::Build {
                    focus: at,
                    armed: true,
                };
                return;
            }
            "Remove" => {
                self.overlay = Overlay::None;
                self.data
                    .build_remove(&item.name)
                    .map(|()| self.show_toast(ToastKind::Info, "Removed", &item.title))
            }
            answer => {
                let approve = answer == "Install";
                self.overlay = Overlay::None;
                let request = item.request.as_deref();
                self.data
                    .build_decide(&item.name, request, approve)
                    .map(|()| {
                        let what = if approve { "Installing" } else { "Turned down" };
                        self.show_toast(ToastKind::Info, what, &item.title);
                    })
            }
        };
        if let Err(e) = result {
            self.show_toast(ToastKind::Error, "Not done", &e);
        }
    }

    /// The profile sheet: Up/Down choose, A does it (twice for what cannot be undone here).
    fn handle_profile_sheet(&mut self, ev: InputEvent, focus: usize, armed: Option<usize>) {
        let Some(entry) = self
            .data
            .profiles()
            .into_iter()
            .find(|p| p.name == self.sheet_profile)
        else {
            self.overlay = Overlay::None;
            return;
        };
        let actions = profile_actions(&entry);
        if ev.just_pressed(Button::B) {
            self.overlay = Overlay::None;
            return;
        }
        let mut focus = focus.min(actions.len().saturating_sub(1));
        if ev.pressed(Button::Up) && focus > 0 {
            focus -= 1;
        }
        if ev.pressed(Button::Down) && focus + 1 < actions.len() {
            focus += 1;
        }
        if !ev.just_pressed(Button::A) {
            // Moving away disarms.
            let armed = armed.filter(|a| *a == focus);
            self.overlay = Overlay::Profile { focus, armed };
            return;
        }
        let name = entry.name.clone();
        let (action, _) = actions[focus];
        let needs_second_press = matches!(action, ProfileAction::Unpair | ProfileAction::Delete);
        if needs_second_press && armed != Some(focus) {
            self.overlay = Overlay::Profile {
                focus,
                armed: Some(focus),
            };
            return;
        }
        self.overlay = Overlay::None;
        let result = match action {
            ProfileAction::Switch => {
                // Whatever is open belongs to the profile being left.
                self.keyboard_open = false;
                self.composer.clear();
                self.upgrade_draft = None;
                self.clear_reply();
                self.data.switch_profile(&name).map(|()| {
                    self.show_toast(ToastKind::Info, "Switching profile", &name);
                    self.open_chat(MAIN_CHAT);
                })
            }
            ProfileAction::Rename => {
                // The keyboard lives with the chat: it opens there holding the name, and
                // Start saves it. The message being written comes back afterwards.
                self.open_chat(MAIN_CHAT);
                let draft = std::mem::replace(&mut self.composer, name.clone());
                self.renaming = Some((RenameTarget::Profile(name.clone()), draft));
                self.keyboard_open = true;
                self.kb = KeyboardState::default();
                self.show_toast(ToastKind::Info, "Rename profile", "");
                Ok(())
            }
            // A profile keeps the kind of agent it has; one with none is asked which.
            ProfileAction::Pair => match entry.agent {
                Some(kind) => self
                    .data
                    .pair_start(&name, kind == crate::data::AgentKind::Hermes)
                    .map(|()| {
                        self.overlay = Overlay::Pairing;
                    }),
                None => {
                    self.overlay = Overlay::Provider { focus: 0 };
                    Ok(())
                }
            },
            ProfileAction::Unpair => self
                .data
                .unpair_profile(&name)
                .map(|()| self.show_toast(ToastKind::Info, "Unpaired", &name)),
            ProfileAction::Delete => self
                .data
                .delete_profile(&name)
                .map(|()| self.show_toast(ToastKind::Info, "Profile deleted", &name)),
        };
        if let Err(e) = result {
            self.show_toast(ToastKind::Error, "Not done", &e);
        }
    }

    fn activate_settings(&mut self, focused: Option<FocusId>, _ui: &mut Ui) {
        use screens::setting_id as sid;
        if focused == Some(sid::NEW_PROFILE) {
            match self.data.create_profile() {
                // A new profile is for an agent: which kind is the first thing asked.
                Ok(name) => {
                    self.sheet_profile = name;
                    self.overlay = Overlay::Provider { focus: 0 };
                }
                Err(e) => self.show_toast(ToastKind::Error, "No new profile", &e),
            }
            self.mark_dirty();
            return;
        }
        if let Some(i) = focused.filter(|id| *id >= sid::BUILD_BASE) {
            if let Some(b) = self.data.builds().get((i - sid::BUILD_BASE) as usize) {
                self.sheet_build = b.name.clone();
                self.overlay = Overlay::Build {
                    focus: 0,
                    armed: false,
                };
                self.mark_dirty();
            }
            return;
        }
        if let Some(i) = focused.filter(|id| *id >= sid::PROFILE_BASE) {
            if let Some(p) = self.data.profiles().get((i - sid::PROFILE_BASE) as usize) {
                self.sheet_profile = p.name.clone();
                self.overlay = Overlay::Profile {
                    focus: 0,
                    armed: None,
                };
                self.mark_dirty();
            }
            return;
        }
        if focused == Some(sid::LEAVE_KEEP) || focused == Some(sid::LEAVE_STOP) {
            self.leave(focused == Some(sid::LEAVE_STOP));
            return;
        }
        if let Some(id) = focused {
            self.adjust_setting(id, 1);
        }
    }

    /// Changes the focused setting: a switch flips, a choice steps by `dir` (wrapping). The
    /// change goes to the daemon, which saves it; the app re-applies settings when they change.
    fn adjust_setting(&mut self, id: FocusId, dir: i32) {
        use screens::setting_id as sid;
        let step = |len: usize, cur: usize| ((cur as i32 + dir).rem_euclid(len as i32)) as usize;
        let result = match id {
            sid::SIZE => {
                let all = goblin_ui_kit::UiSize::ALL;
                let cur = all
                    .iter()
                    .position(|s| *s == self.theme.ui_size)
                    .unwrap_or(1);
                let next = all[step(all.len(), cur)];
                self.data
                    .set_setting("appearance.ui_size", next.id().into())
            }
            sid::MODE => {
                let next = if self.theme.mode == Mode::Dark {
                    "light"
                } else {
                    "dark"
                };
                self.data.set_setting("appearance.mode", next.into())
            }
            sid::CHAT_THEME => {
                let all = goblin_ui_kit::theme::CHAT_THEMES;
                let cur = all
                    .iter()
                    .position(|t| t.id == self.theme.chat_theme.id)
                    .unwrap_or(0);
                let next = all[step(all.len(), cur)].id;
                self.data.set_setting("appearance.chat_theme", next.into())
            }
            sid::AVATAR => {
                let all = AvatarSize::ALL;
                let cur = all
                    .iter()
                    .position(|a| *a == self.theme.avatar)
                    .unwrap_or(2);
                let next = avatar_id(all[step(all.len(), cur)]);
                self.data.set_setting("appearance.avatar_size", next.into())
            }
            sid::REDUCE_MOTION => self
                .data
                .set_setting("appearance.reduce_motion", (!self.reduce_motion).into()),
            sid::SHOW_STEPS => {
                let on = !self.show_steps();
                self.data.set_setting("hermes.show_steps", on.into())
            }
            sid::VOICE_TO_VOICE => {
                let on = !self.data.voice_to_voice();
                self.data.set_voice_to_voice(on)
            }
            #[cfg(feature = "live-video")]
            sid::LIVE_VIDEO => {
                let on = !self.setting_bool("voice.live_video", false);
                self.data.set_setting("voice.live_video", on.into())
            }
            sid::CALL_GREETING => {
                let on = !self.setting_bool("voice.call_greeting", false);
                self.data.set_setting("voice.call_greeting", on.into())
            }
            sid::LIGHTS => {
                let on = self.lights_on();
                self.data
                    .set_setting("leds.mode", (if on { "off" } else { "presence" }).into())
            }
            sid::VIBRATE => {
                let on = !self.setting_bool("haptics.enabled", true);
                self.data.set_setting("haptics.enabled", on.into())
            }
            sid::AUTOSTART => {
                let on = !self.data.autostart().unwrap_or(false);
                self.data.set_autostart(on)
            }
            sid::BUILDS => {
                let all = goblin_ipc::types::BuildAccess::ALL;
                let cur = all
                    .iter()
                    .position(|s| *s == self.data.consent().builds)
                    .unwrap_or(0);
                self.data.set_build_access(all[step(all.len(), cur)])
            }
            sid::FILES => {
                let all = goblin_ipc::types::FileScope::ALL;
                let cur = all
                    .iter()
                    .position(|s| *s == self.data.consent().files)
                    .unwrap_or(0);
                self.data.set_file_scope(all[step(all.len(), cur)])
            }
            // Profile rows open a sheet with A; Left and Right do nothing on them.
            id if id >= sid::PROFILE_BASE || id == sid::NEW_PROFILE => Ok(()),
            id if sid::CONSENT.contains(&id) => {
                let kind = match sid::CONSENT.iter().position(|c| *c == id) {
                    Some(0) => ConsentKind::Shell,
                    Some(1) => ConsentKind::FileRead,
                    Some(2) => ConsentKind::FileWrite,
                    Some(4) => ConsentKind::FileWriteOutsideHome,
                    _ => ConsentKind::DropIns,
                };
                let on = !kind.get(&self.data.consent());
                self.data.set_consent(kind, on)
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            self.show_toast(ToastKind::Error, "Not changed", &e);
        }
        self.apply_settings();
        self.mark_dirty();
    }

    fn setting_bool(&self, key: &str, default: bool) -> bool {
        self.data
            .setting(key)
            .and_then(|v| v.as_bool())
            .unwrap_or(default)
    }

    fn lights_on(&self) -> bool {
        self.data
            .setting("leds.mode")
            .and_then(|v| v.as_str().map(|s| s != "off"))
            .unwrap_or(true)
    }

    /// Applies the appearance settings the provider holds to the theme. A setting the provider
    /// does not know leaves the current value alone.
    fn apply_settings(&mut self) {
        self.settings_seen = self.data.settings_rev();
        let get = |k: &str| self.data.setting(k);
        let text = |k: &str| get(k).and_then(|v| v.as_str().map(str::to_owned));
        if let Some(size) =
            text("appearance.ui_size").and_then(|s| goblin_ui_kit::UiSize::from_id(&s))
        {
            if size != self.theme.ui_size {
                self.theme.set_ui_size(size);
            }
        }
        match text("appearance.mode").as_deref() {
            Some("dark") if self.theme.mode != Mode::Dark => self.theme.set_mode(Mode::Dark),
            Some("light") if self.theme.mode != Mode::Light => self.theme.set_mode(Mode::Light),
            _ => {} // "system": keep what the app started with
        }
        if let Some(ct) = text("appearance.chat_theme") {
            if ct != self.theme.chat_theme.id {
                self.theme.set_chat_theme(&ct);
            }
        }
        if let Some(a) = text("appearance.avatar_size") {
            if let Some(size) = AvatarSize::ALL.iter().find(|s| avatar_id(**s) == a) {
                self.theme.avatar = *size;
            }
        }
        if let Some(rm) = get("appearance.reduce_motion").and_then(|v| v.as_bool()) {
            self.reduce_motion = rm;
            self.theme.reduce_motion = rm;
        }
    }

    /// Forces a specific screen for `--screenshot`.
    pub fn force_screen(&mut self, name: &str) -> bool {
        // "screen@scenario" applies a demo scenario first (mock data only).
        if let Some((screen, scenario)) = name.split_once('@') {
            self.data.set_demo_scenario(scenario);
            if scenario == "long" {
                // Open the first side chat so its long title shows in the header.
                if screen == "chat" {
                    return self.force_screen("sidechat");
                }
            }
            return self.force_screen(screen);
        }
        self.stack.clear();
        match name {
            "chat" => {
                // As on the device: a chat opens at its newest message.
                self.autoscroll_bottom(Screen::Chat.key());
            }
            // The profiles in Settings (scrolled to them), a profile's sheet, and pairing.
            "profiles"
            | "profile-sheet"
            | "pairing"
            | "pairing-token"
            | "pairing-failed"
            | "welcome"
            | "provider"
            | "pairing-hermes"
            | "pairing-hermes-connecting"
            | "pairing-hermes-failed" => {
                self.push(Screen::Settings);
                let row = screens::setting_id::PROFILE_BASE + 1;
                self.settings_tab = screens::SettingsTab::of(row);
                self.focus_request = Some(row);
                if name == "profile-sheet" {
                    self.sheet_profile = "work".into();
                    self.overlay = Overlay::Profile {
                        focus: 0,
                        armed: None,
                    };
                }
                if name == "welcome" {
                    self.stack.clear();
                    self.overlay = Overlay::Welcome;
                }
                if name == "pairing-hermes-connecting" {
                    self.data.set_demo_scenario("pairing-connecting");
                    self.overlay = Overlay::Pairing;
                }
                if name == "pairing-hermes-failed" {
                    self.data.set_demo_scenario("pairing-failed");
                    self.data.set_demo_scenario("pairing-as-hermes");
                    self.overlay = Overlay::Pairing;
                }
                if name == "pairing-token" || name == "pairing-failed" {
                    self.data.set_demo_scenario(if name == "pairing-token" {
                        "token"
                    } else {
                        "pairing-failed"
                    });
                    self.overlay = Overlay::Pairing;
                }
                if name == "pairing" || name == "pairing-hermes" {
                    let _ = self.data.pair_start("work", name == "pairing-hermes");
                    self.overlay = Overlay::Pairing;
                }
                if name == "provider" {
                    self.sheet_profile = "work".into();
                    self.overlay = Overlay::Provider { focus: 1 };
                }
            }
            // The command sheet: what is pinned, every command, being searched, or our own
            // few as an older plugin leaves it.
            "commands" | "commands-all" | "commands-find" | "commands-older" => {
                self.data.set_demo_scenario("hermes");
                if name != "commands-older" {
                    self.data.set_demo_scenario("hermes-commands");
                }
                self.autoscroll_bottom(Screen::Chat.key());
                self.open_commands();
                if matches!(name, "commands-all" | "commands-find") {
                    self.show_commands(commands::Tab::Commands);
                }
                if name == "commands-find" {
                    self.sheet.filter = "se".into();
                    self.sheet.typing = true;
                    self.restart_commands();
                }
            }
            "pills" | "pills-long" => {
                // Worst cases for the 60-character budget: many short, or a few long.
                let demo: &[&str] = if name == "pills" {
                    &[
                        "Yes please",
                        "No thanks",
                        "Maybe later",
                        "Tell me more",
                        "Why not?",
                        "Sure, go on",
                    ]
                } else {
                    &[
                        "I'd like the first one",
                        "Show me the others too",
                        "Not today",
                    ]
                };
                self.data
                    .set_demo_quick_replies(demo.iter().map(|s| s.to_string()).collect());
            }
            "panel" => {
                self.autoscroll_bottom(Screen::Chat.key());
                self.open_panel();
                self.panel_anim.snap(1.0);
            }
            "volume" => {
                self.sysvol = Some(goblin_platform::sysvol::SystemVolume {
                    percent: 40,
                    muted: false,
                    headphones: false,
                });
                self.sysvol_hud_until_ms = u64::MAX;
            }
            "sidechat" => {
                if let Some(id) = self.data.side_chats().first().map(|c| c.id.clone()) {
                    self.open_chat(&id);
                }
            }
            "settings" => {
                self.push(Screen::Settings);
                self.settings_tab = screens::SettingsTab::Display;
            }
            "controls" => {
                self.autoscroll_bottom(Screen::Chat.key());
                self.open_controls();
            }
            "settings-device" => {
                self.push(Screen::Settings);
                self.settings_tab = screens::SettingsTab::Device;
            }
            "build-sheet" => {
                self.push(Screen::Settings);
                self.settings_tab = screens::SettingsTab::Access;
                self.sheet_build = "battery.check".into();
                self.overlay = Overlay::Build {
                    focus: 0,
                    armed: false,
                };
            }
            "settings-alerts" | "settings-access" => {
                self.push(Screen::Settings);
                self.settings_tab = if name == "settings-alerts" {
                    screens::SettingsTab::Alerts
                } else {
                    screens::SettingsTab::Access
                };
            }
            "call" => {
                self.autoscroll_bottom(Screen::Chat.key());
                let _ = self.data.call_start();
                self.call_avatar.snap(1.0);
            }
            "viewer" => {
                self.viewer_items = self
                    .data
                    .main_chat()
                    .iter()
                    .flat_map(|t| t.media.iter().cloned())
                    .collect();
                self.overlay = Overlay::Viewer { index: 0 };
            }
            "recording" => {
                self.autoscroll_bottom(Screen::Chat.key());
                self.overlay = Overlay::Voice {
                    level: 0.6,
                    start_ms: 0,
                };
            }
            // A note most of the way through, and one in its last seconds.
            "recording-half" | "recording-late" => {
                self.autoscroll_bottom(Screen::Chat.key());
                self.voice_demo_ms = if name == "recording-half" {
                    33_000
                } else {
                    54_000
                };
                self.overlay = Overlay::Voice {
                    level: 0.6,
                    start_ms: 0,
                };
            }
            "keyboard" => {
                self.composer = "Draft reply".into();
                self.keyboard_open = true;
                self.autoscroll_bottom(Screen::Chat.key());
            }
            "voice" => {
                self.overlay = Overlay::Voice {
                    level: 0.6,
                    start_ms: 0,
                };
            }
            "confirm" => {
                self.overlay = Overlay::Confirm {
                    title: "Unlink account?",
                    message: "Chat and voice keep working.",
                    confirm: "Unlink",
                    danger: true,
                    focus: 0,
                    then: ConfirmAction::Nothing,
                };
            }
            "toast" => {
                self.show_toast(ToastKind::Success, "Profile renamed", "work");
            }
            _ => return false,
        }
        true
    }

    /// Renders the whole UI into `canvas`.
    pub fn render(&mut self, canvas: &mut Canvas, ui: &mut Ui, now_ms: u64) {
        // Whatever card this frame draws is the one that can be answered after it.
        self.card_shown = None;
        self.sheet_shown = None;
        if matches!(self.overlay, Overlay::Upgrade) {
            self.dirty = false;
            self.card_seen = None;
            let bounds = Rect::new(0., 0., canvas.width() as f32, canvas.height() as f32);
            let theme = self.theme.clone();
            let mut p = Painter::new(canvas, ui, &theme, now_ms);
            p.clear_page();
            self.draw_upgrade(&mut p, bounds);
            return;
        }
        self.draw_frame(canvas, ui, now_ms);
        // A card that was not drawn is off the screen: when it is back, its answers have
        // their first moment again.
        if self.card_shown.is_none() {
            self.answers_shown = None;
        }
    }

    #[cfg(feature = "live-video")]
    pub fn video_failed(&mut self) {
        self.data.video_failed();
        self.mark_dirty();
    }
    #[cfg(feature = "live-video")]
    pub fn video_frame(&self) -> Option<std::sync::Arc<crate::live_video::Frame>> {
        // The call never obscures an approval, keyboard, or other overlay.
        if self.active() != Screen::Chat
            || self.data.call().is_none()
            || !matches!(self.overlay, Overlay::None)
            || self.keyboard_open
            || self.waiting_request().is_some()
            || self.toast.is_some()
            || self.sysvol_hud_until_ms != 0
        {
            return None;
        }
        self.data.video_frame()
    }

    /// Draws one frame ([`App::render`]).
    fn draw_frame(&mut self, canvas: &mut Canvas, ui: &mut Ui, now_ms: u64) {
        self.now_ms = now_ms;
        self.dirty = false;
        self.theme.reduce_motion = self.reduce_motion;
        let active = self.active();
        let key = active.key();

        // Begin focus for this screen. Within the same screen, keep the live focus so D-pad
        // movement persists between frames; on entering a screen, restore its remembered focus.
        let keep = if let Some(id) = self.focus_request.take() {
            Some(id)
        } else if self.last_key == Some(key) {
            ui.focus.current()
        } else {
            // A screen seen for the first time starts at its first item (`ensure`), not at
            // whatever id the previous screen had focused.
            // Chat starts at the composer (focus id 1).
            ui.memory.get(key).or((active == Screen::Chat).then_some(1))
        };
        self.last_key = Some(key);
        ui.focus.begin(keep);
        ui.ring.begin();

        let bounds = Rect::new(0.0, 0.0, canvas.width() as f32, canvas.height() as f32);
        // Paint against a snapshot of the theme so `self` stays free for `&mut self` screen
        // dispatch while the borrow-held Painter is alive. Live re-theming takes effect next
        // frame, which is imperceptible.
        let theme = self.theme.clone();
        #[cfg(feature = "live-video")]
        let (theme, showing_video) = {
            // Use the existing CPU or GPU page clear. Never recolour an
            // overlay, the avatar fallback, or the owner's saved theme.
            let picture = self.video_frame();
            let mut theme = theme;
            if let Some([r, g, b]) = picture.as_ref().and_then(|frame| frame.matte) {
                theme.pal.page = Color::rgb(r, g, b);
            }
            self.video_on_screen = picture.is_some();
            (theme, self.video_on_screen)
        };
        #[cfg(not(feature = "live-video"))]
        let showing_video = false;
        let prof0 = std::time::Instant::now();
        let mut p = Painter::new(canvas, ui, &theme, now_ms);
        p.clear_page();

        // Chrome: no title bar. A floating header (tabs or the screen's name top-left, the avatar
        // centred on Chat, the status pill top-right) and the hint bar at the bottom.
        let m = self.theme.metrics;
        let hintbar = Rect::new(bounds.x, bounds.bottom() - m.hintbar, bounds.w, m.hintbar);
        let dev = self.data.status();
        let activity = self.data.activity();
        let show_steps = self.show_steps();
        let call_caption = self.data.call().map(|c| match (c.muted, c.phase) {
            (_, crate::data::CallPhase::Connecting) => "calling…",
            (true, _) => "on a call · muted",
            #[cfg(feature = "live-video")]
            _ if self.data.video_unavailable() => "Video unavailable",
            (_, crate::data::CallPhase::Listening) => "is listening",
            (_, crate::data::CallPhase::Thinking) => "is thinking",
            (_, crate::data::CallPhase::Speaking) => "is speaking",
        });
        let state_caption: &str = match (p.ui.mascot.state(), dev.link) {
            (_, LinkState::Reconnecting) => "reconnecting…",
            (_, LinkState::NotPaired) => "not paired",
            (_, LinkState::Error) => "not connected",
            _ if call_caption.is_some() => call_caption.unwrap_or(""),
            (goblin_ui_kit::MascotState::Listening, _) => "is listening",
            (goblin_ui_kit::MascotState::Speaking, _) => "is speaking",
            // With its steps in the chat, the caption does not say them again.
            (goblin_ui_kit::MascotState::Thinking, _) if !activity.is_empty() && !show_steps => {
                &activity
            }
            (goblin_ui_kit::MascotState::Thinking, _) => "is working",
            (goblin_ui_kit::MascotState::Idle, _) => "",
        };
        let clock = if self.fixed_clock {
            "7:58".to_owned()
        } else {
            self.clock_text = local_clock();
            self.clock_text.clone()
        };
        let on_chat = active == Screen::Chat;
        let side_title = if on_chat {
            self.data.active_chat_title().map(str::to_owned)
        } else {
            None
        };
        let agent_name = self.data.agent_name().to_owned();
        // The avatar's current picture: a clip frame while it animates, else the still.
        let avatar_state = if self.reduce_motion {
            None
        } else {
            self.avatar_state()
        };
        let now = self.now_ms;
        // Copied out (a few hundred kB, only on frames that redraw) so the rest of the frame
        // can borrow the app freely.
        let avatar_owned: Option<goblin_ui_kit::Image> = match self.avatar.as_mut() {
            Some(a) => match avatar_state {
                Some(state)
                    if a.frame_index(state, now).is_some()
                        || a.frame_index("idle", now).is_some() =>
                {
                    a.frame(state, now).cloned()
                }
                _ => a.poster().cloned(),
            },
            None => None,
        };
        // A Hermes with no picture of its own has Nous Research's.
        let hermes = self.data.agent_kind() == Some(crate::data::AgentKind::Hermes);
        let avatar_image = avatar_owned
            .as_ref()
            .or_else(|| hermes.then(|| hermes_face(self.theme.mode)).flatten());
        let settings_items = screens::SettingsTab::ALL.map(|t| t.item());
        let header = Header {
            back_title: side_title.as_deref(),
            // Only Settings has pages to turn.
            tabs: if active == Screen::Settings {
                &settings_items
            } else {
                &[]
            },
            selected: screens::SettingsTab::ALL
                .iter()
                .position(|t| *t == self.settings_tab)
                .unwrap_or(0),
            tab_labels: active == Screen::Settings,
            // During a call the avatar grows (shown even if the owner hides it otherwise).
            avatar_px: if on_chat && !showing_video {
                let base = self.theme.avatar.diameter() * self.theme.scale;
                let call = (base.max(44.0 * self.theme.scale) * 1.9).min(bounds.h * 0.3);
                let g = self.call_avatar.value();
                (base + (call - base) * g).round()
            } else {
                0.0
            },
            avatar: avatar_image,
            call: (on_chat && self.data.call().is_some()).then(|| {
                let c = self.data.call().unwrap_or(crate::data::CallView {
                    phase: crate::data::CallPhase::Connecting,
                    muted: false,
                });
                goblin_ui_kit::widgets::CallControls {
                    muted: c.muted,
                    speaking: c.phase == crate::data::CallPhase::Speaking,
                }
            }),
            name: &agent_name,
            state_caption: if on_chat { state_caption } else { "" },
            fade: on_chat && !showing_video,
            link: dev.link,
            battery: dev.battery,
            charging: dev.charging,
            clock: &clock,
        };
        let band = p.header_band(&header);
        let below_header = Rect::new(
            bounds.x,
            bounds.y + p.header_row(),
            bounds.w,
            bounds.h - p.header_row() - self.bar_h(),
        );
        // Chat scrolls under the header (which fades it out); other screens start below it.
        let body_area = if on_chat {
            // The keyboard takes its room from the bottom, so the newest messages stay in view.
            let kb = if self.keyboard_open {
                p.keyboard_height()
            } else {
                0.0
            };
            Rect::new(bounds.x, bounds.y, bounds.w, bounds.h - self.bar_h() - kb)
        } else {
            below_header
        };
        self.chat_top_inset = band;
        self.body_h = body_area.h;

        // Body (scrollable screens draw their content and report height).
        let scroll = self.scroll_shown_of(key);
        // The scroll moves by whole pixels: text and edges then look the same wherever a
        // piece has scrolled to, which is also what lets it be drawn once and moved.
        let scroll = scroll.round();
        let prof1 = std::time::Instant::now();
        // The picture replaces the transcript. Preserve its scroll position
        // without laying out or focusing invisible message actions on every frame.
        let content_h = if showing_video {
            self.content_h_of(key) + body_area.h
        } else {
            self.render_body(&mut p, active, body_area, scroll)
        };
        let prof2 = std::time::Instant::now();
        let max_scroll = (content_h - body_area.h).max(0.0);
        if on_chat && !showing_video {
            if let Some(before) = self.hold_view.take() {
                let grown = max_scroll - before;
                if grown > 0.5 {
                    // Move the view by what was added above it, then draw the frame again
                    // from the start so the jump is never shown.
                    let target = self.scroll_of(key) + grown;
                    self.set_scroll(key, target);
                    for (k, v) in self.scroll_shown.iter_mut() {
                        if *k == key {
                            *v += grown;
                        }
                    }
                    self.set_content_h(key, max_scroll);
                    self.pin_bottom = (target >= max_scroll - 0.5).then_some(key);
                    // Keep newly drawn sprite pixels, but discard this pass's placements.
                    ui.sprites.placed.clear();
                    return self.render(canvas, ui, now_ms);
                }
            }
            // Within half a screen of the oldest message shown: ask for older ones.
            if self.scroll_of(key) < body_area.h * 0.5
                && (self.pin_bottom != Some(key) || max_scroll < 1.0)
            {
                self.want_older = true;
            }
        }
        self.set_content_h(key, max_scroll);
        if self.pin_bottom == Some(key) && (self.scroll_of(key) - max_scroll).abs() > 0.5 {
            self.set_scroll(key, max_scroll);
            self.mark_dirty(); // draw once more at the new bottom
        }
        // Lists that continue past the edge fade out there (Chat fades its own transcript).
        if !on_chat {
            if scroll < max_scroll - 1.0 {
                p.edge_fade(body_area, true);
            }
            if scroll > 1.0 {
                p.edge_fade(body_area, false);
            }
        }
        // The header changes when what it shows does, not when the chat under it moves.
        let header_key = goblin_ui_kit::widgets::sprite_key(&(
            0x4Du8,
            (header.back_title, header.selected, header.tabs.len()),
            (
                header.avatar_px.to_bits(),
                header.name,
                header.state_caption,
            ),
            (
                header.fade,
                header.link as u8,
                header.battery,
                header.charging,
                header.clock,
            ),
            header.avatar.map(image_key),
            bounds.w.to_bits(),
        ));
        p.sprite(
            header_key,
            Rect::new(bounds.x, bounds.y, bounds.w, band + m.pad * 2.0),
            false,
            |p, r| {
                p.header(Rect::new(r.x, r.y, r.w, bounds.h), &header);
                0.0
            },
        );

        // Hint bar.
        self.settings_a_does = p.ui.focus.current().and_then(|id| {
            use screens::setting_id as sid;
            if id == sid::LEAVE_KEEP || id == sid::LEAVE_STOP {
                Some("Leave")
            } else if id >= sid::PROFILE_BASE || id == sid::NEW_PROFILE {
                Some("Open")
            } else {
                None
            }
        });
        let hints = self.hints_for(active);
        let hints_key = goblin_ui_kit::widgets::sprite_key(&(
            0x41u8,
            hints
                .items()
                .iter()
                .map(|h| (h.button as u8, h.label))
                .collect::<Vec<_>>(),
            hintbar.w.to_bits(),
        ));
        if self.hint_bar_shown() && !showing_video {
            p.sprite(hints_key, hintbar, false, |p, r| {
                p.hint_bar(r, &hints);
                0.0
            });
        }

        // Overlays.
        let prof3 = std::time::Instant::now();
        self.render_overlay(&mut p, bounds);

        // Keep focus above its content but below transient notifications. The viewer
        // covers the screen and has nothing to focus.
        if showing_video
            || self.messages.focused().is_some()
            || matches!(
                self.overlay,
                Overlay::Viewer { .. }
                    | Overlay::Profile { .. }
                    | Overlay::Pairing
                    | Overlay::Provider { .. }
                    | Overlay::Commands
                    | Overlay::Welcome
                    | Overlay::Controls
                    | Overlay::Build { .. }
            )
        {
            p.ui.ring.target = None;
        }
        let ring_moving = p.draw_focus_ring();

        // A reply is being spoken: say how to skip it.
        if self.data.speaking() && self.sysvol_hud_until_ms == 0 && self.toast.is_none() {
            draw_pill(&mut p, bounds, Icon::Volume, "Speaking · B to skip");
        }

        // System volume bar (volume keys).
        if self.sysvol_hud_until_ms != 0 {
            if let Some(v) = self.sysvol {
                draw_volume_hud(&mut p, bounds, v);
            }
        }

        // Toast.
        if let Some(t) = &self.toast {
            let toast = Toast {
                kind: t.kind,
                title: &t.title,
                body: &t.body,
            };
            p.toast(bounds, &toast);
        }

        // Finish focus + scroll into view.
        if self.messages.focused().is_none() {
            self.finish_focus_scrolled(ui, key, body_area, max_scroll);
        }
        self.ring_moving = ring_moving;
        if ring_moving {
            self.mark_dirty();
        }
        let ms = |a: std::time::Instant, b: std::time::Instant| (b - a).as_secs_f32() * 1000.0;
        self.phase_ms = [
            ms(prof0, prof1),
            ms(prof1, prof2),
            ms(prof2, prof3),
            ms(prof3, std::time::Instant::now()),
        ];
    }

    fn render_body(&mut self, p: &mut Painter, active: Screen, body: Rect, scroll: f32) -> f32 {
        self.steps_shown = None;
        match active {
            Screen::Chat => {
                // The card is laid out first: which answers there are depends on how much
                // of the request it can show. The keyboard and the recorder take its place.
                let card = self
                    .waiting_request()
                    .filter(|_| !self.keyboard_open)
                    .map(|r| {
                        let card = screens::card_layout(p, &r, body, self.chat_top_inset);
                        (r, card)
                    });
                if matches!(self.overlay, Overlay::None) {
                    self.card_shown = card.clone();
                    if !self.keyboard_open {
                        self.card_seen = card.as_ref().map(|(r, _)| r.id.clone());
                    }
                }
                let request = self.chat_request();
                // What the card offers from this frame on, and since when it has.
                let offered = request.clone().filter(|_| self.card_shown.is_some());
                if offered.as_ref() != self.answers_shown.as_ref().map(|(shown, _)| shown) {
                    self.answers_shown = offered.map(|shown| (shown, self.now_ms));
                }
                let pills = self.answer_pills();
                let quick: Vec<&str> = pills.iter().map(String::as_str).collect();
                let show_steps = self.show_steps();
                let (content_h, steps_shown) = screens::chat(
                    p,
                    &*self.data,
                    body,
                    scroll,
                    &self.composer,
                    self.keyboard_open,
                    &quick,
                    request.as_ref().zip(card.as_ref().map(|(_, card)| card)),
                    self.chat_top_inset,
                    match self.overlay {
                        Overlay::Voice {
                            level, start_ms, ..
                        } => Some((
                            self.now_ms.saturating_sub(start_ms) + self.voice_demo_ms,
                            u64::from(self.data.note_cap_s()) * 1000,
                            level,
                            // In the chat a note is on R1, as the composer says.
                            self.talk_button.unwrap_or(Button::R1),
                        )),
                        _ => None,
                    },
                    self.appear.map(|(start, from)| {
                        let t = self.now_ms.saturating_sub(start) as f32 / APPEAR_MS as f32;
                        (from, goblin_ui_kit::anim::ease_out_cubic(t))
                    }),
                    &mut self.pics,
                    show_steps.then(|| self.data.steps()),
                    &mut self.messages,
                );
                self.steps_shown = steps_shown;
                content_h
            }
            Screen::Settings => {
                let snap = screens::SettingsSnapshot {
                    size: self.theme.ui_size.label(),
                    mode: if self.theme.mode == Mode::Dark {
                        "Dark"
                    } else {
                        "Light"
                    },
                    chat_theme: self.theme.chat_theme.label,
                    avatar: self.theme.avatar.label(),
                    #[cfg(feature = "live-video")]
                    live_video: self
                        .data
                        .setting("voice.live_video")
                        .and_then(|v| v.as_bool()),
                    call_greeting: self.setting_bool("voice.call_greeting", false),
                    hermes: self.data.agent_kind() == Some(crate::data::AgentKind::Hermes),
                    show_steps: (self.data.agent_kind() == Some(crate::data::AgentKind::Hermes))
                        .then(|| self.show_steps()),
                    lights: self.lights_on(),
                    vibrate: self.setting_bool("haptics.enabled", true),
                    autostart: self.data.autostart(),
                    profiles: self.data.profiles(),
                    consent: self.data.consent(),
                    builds: self.data.builds(),
                    device: {
                        let d = self.data.status();
                        let link = match d.link {
                            LinkState::Connected => "Connected",
                            LinkState::Reconnecting => "Reconnecting",
                            LinkState::NotPaired => "Not paired",
                            LinkState::Error => "Error",
                        };
                        let battery = if d.charging {
                            format!("{}%, charging", d.battery)
                        } else {
                            format!("{}%", d.battery)
                        };
                        let agent = self.data.agent_kind().map_or("Agent", |k| k.label());
                        let mut lines = vec![(agent, link.to_owned()), ("Battery", battery)];
                        if !d.storage.is_empty() {
                            lines.push(("Storage", d.storage.clone()));
                        }
                        if !d.temperature.is_empty() {
                            lines.push(("Temperature", d.temperature.clone()));
                        }
                        if !d.last_error.is_empty() {
                            lines.push(("Last problem", d.last_error.clone()));
                        }
                        lines.push(("Version", env!("CARGO_PKG_VERSION").to_owned()));
                        lines
                    },
                    voice_to_voice: self.data.voice_to_voice(),
                    reduce_motion: self.reduce_motion,
                };
                screens::settings(p, &snap, self.settings_tab, body, scroll)
            }
        }
    }

    fn render_overlay(&mut self, p: &mut Painter, bounds: Rect) {
        match &self.overlay {
            Overlay::Messages => self.draw_message_menu(p, bounds),
            Overlay::Upgrade => {} // Already drawn in place of the chat.
            Overlay::None => {
                if self.keyboard_open && self.active() == Screen::Chat {
                    let kbh = p.keyboard_height();
                    let kb_rect = Rect::new(
                        bounds.x,
                        bounds.bottom() - self.theme.metrics.hintbar - kbh,
                        bounds.w,
                        kbh,
                    );
                    let draft = self.composer.replace('\n', " ");
                    p.keyboard(kb_rect, &self.kb, &draft);
                }
            }
            Overlay::Voice {
                level, start_ms, ..
            } => {
                // On Chat the composer itself is the recorder. Elsewhere, the same bar floats
                // above the hint bar.
                if self.active() != Screen::Chat {
                    let m = self.theme.metrics;
                    let bar = Rect::new(
                        bounds.x + m.pad,
                        bounds.bottom() - self.bar_h() - m.row - m.pad,
                        bounds.w - m.pad * 2.0,
                        m.row,
                    );
                    p.canvas.fill_rrect(bar, bar.h * 0.5, p.theme.pal.surface);
                    p.recorder_bar(
                        bar,
                        self.now_ms.saturating_sub(*start_ms) + self.voice_demo_ms,
                        u64::from(self.data.note_cap_s()) * 1000,
                        *level,
                        // Away from the chat only F1 talks.
                        self.talk_button.unwrap_or(Button::F1),
                        false,
                    );
                }
            }
            Overlay::Confirm {
                title,
                message,
                confirm,
                danger,
                focus,
                ..
            } => {
                let dlg = ConfirmDialog {
                    title,
                    message,
                    confirm,
                    cancel: "Cancel",
                    danger: *danger,
                    focus: *focus,
                };
                p.confirm_dialog(bounds, &dlg);
            }
            Overlay::Profile { focus, armed } => {
                let entry = self
                    .data
                    .profiles()
                    .into_iter()
                    .find(|e| e.name == self.sheet_profile);
                if let Some(entry) = entry {
                    draw_profile_sheet(p, bounds, &entry, *focus, *armed);
                }
            }
            Overlay::Pairing => {
                if let Some(view) = self.data.pairing() {
                    draw_pairing(p, bounds, &view);
                }
            }
            Overlay::Provider { focus } => {
                draw_provider(p, bounds, &self.sheet_profile, *focus);
            }
            Overlay::Commands => self.render_commands(p, bounds),
            Overlay::Controls => {
                // Over the chat list or the command sheet, it stays where it is behind the
                // card.
                if let Some(focus) = self.controls_over_list {
                    self.render_panel(p, bounds, focus);
                }
                if self.controls_over_commands {
                    self.render_commands(p, bounds);
                }
                let rows: Vec<(Button, String, bool)> = self
                    .controls
                    .iter()
                    .filter(|(_, label)| !label.is_empty())
                    .map(|(b, l)| (*b, (*l).to_owned(), false))
                    .collect();
                draw_button_list(p, bounds, "Controls", &rows);
            }
            Overlay::Welcome => {
                let m = p.m();
                p.scrim(bounds);
                let pad = m.pad * 1.5;
                let w = (bounds.w * 0.6).min(m.grid * 44.0);
                let card = bounds.centered(w, pad * 2.0 + m.title * 1.8 + m.body * 1.6);
                p.canvas
                    .fill_rrect(card, m.radius_card, p.theme.pal.surface);
                p.line(
                    "Goblin Link",
                    TextRole::Title,
                    card.x + pad,
                    card.y + pad,
                    w - pad * 2.0,
                    p.theme.pal.text,
                );
                p.line(
                    "Pair with an agent to start",
                    TextRole::Body,
                    card.x + pad,
                    card.y + pad + m.title * 1.8,
                    w - pad * 2.0,
                    p.theme.pal.text_muted,
                );
            }
            Overlay::Build { focus, armed } => {
                let item = self
                    .data
                    .builds()
                    .into_iter()
                    .find(|b| b.name == self.sheet_build);
                if let Some(item) = item {
                    let whole = draw_build_sheet(p, bounds, &item, *focus, *armed);
                    self.sheet_shown = Some((item, whole));
                }
            }
            Overlay::Viewer { index } => {
                let m = self.theme.metrics;
                let area = Rect::new(bounds.x, bounds.y, bounds.w, bounds.h - m.hintbar);
                p.canvas.fill_rect(area, Color::BLACK);
                let item = self.viewer_items.get(*index).cloned().unwrap_or_default();
                // The playing clip's frame, else the picture (or the clip's poster).
                let fit = |w: u32, h: u32| {
                    let s = (area.w / w.max(1) as f32).min(area.h / h.max(1) as f32);
                    let (dw, dh) = (w as f32 * s, h as f32 * s);
                    Rect::new(area.cx() - dw * 0.5, area.cy() - dh * 0.5, dw, dh)
                };
                let mut shown = false;
                if let Some(frame) = &self.player_frame {
                    p.canvas.draw_image(frame, fit(frame.w, frame.h), 0.0, 1.0);
                    shown = true;
                } else if let Some(img) = item.picture.as_deref().and_then(|x| self.pics.get(x)) {
                    let dst = fit(img.w, img.h);
                    p.canvas.draw_image(img, dst, 0.0, 1.0);
                    shown = true;
                }
                if !shown {
                    p.line_centered(
                        if item.is_video { "Clip" } else { "Loading…" },
                        TextRole::Body,
                        area,
                        Color::WHITE.fade(0.7),
                    );
                }
                if item.is_video && self.player.is_none() {
                    let d = m.row * 1.6;
                    p.canvas
                        .fill_circle(area.cx(), area.cy(), d * 0.5, Color::BLACK.fade(0.55));
                    let disc = Rect::new(area.cx() - d * 0.5, area.cy() - d * 0.5, d, d);
                    p.icon_centered(Icon::ChevronRight, d * 0.7, disc, Color::WHITE);
                }
                // How far the clip has got, as a line along the bottom, once its length is known.
                if let (true, Some(len)) = (self.player_frame.is_some(), self.clip_secs) {
                    let t = (self.clip_pos / len.max(0.1)).clamp(0.0, 1.0);
                    let h = (m.hairline * 3.0).max(3.0);
                    let track = Rect::new(area.x, area.bottom() - h, area.w, h);
                    p.canvas.fill_rect(track, Color::WHITE.fade(0.25));
                    p.canvas
                        .fill_rect(Rect::new(track.x, track.y, track.w * t, h), Color::WHITE);
                }
                // Caption: what it is, and where in the set.
                let n = self.viewer_items.len();
                let caption = if n > 1 {
                    format!("{}  ·  {} of {}", item.label, index + 1, n)
                } else {
                    item.label.clone()
                };
                if !caption.trim().is_empty() {
                    let cw =
                        (p.measure(&caption, TextRole::Caption) + m.pad * 2.0).min(area.w * 0.9);
                    let pill = Rect::new(
                        area.cx() - cw * 0.5,
                        area.bottom() - m.row * 0.9,
                        cw,
                        m.caption * 1.8,
                    );
                    p.canvas
                        .fill_rrect(pill, pill.h * 0.5, Color::BLACK.fade(0.6));
                    p.line_centered(&caption, TextRole::Caption, pill, Color::WHITE);
                }
            }
            Overlay::Panel { focus } => {
                self.render_panel(p, bounds, *focus);
            }
        }
    }

    /// The navigation panel: the agent, the tabs, the side chats with unread dots, then the
    /// device entries. It slides in from the left over a dimmed screen.
    fn render_panel(&self, p: &mut Painter, bounds: Rect, focus: usize) {
        let m = self.theme.metrics;
        let v = self.panel_anim.value().clamp(0.0, 1.0);
        let dim = if self.theme.mode == Mode::Dark {
            0.6
        } else {
            0.4
        };
        // The hint bar stays clear: it names the panel's buttons.
        p.canvas.fill_rect(
            Rect::new(bounds.x, bounds.y, bounds.w, bounds.h),
            Color::BLACK.fade(dim * v),
        );
        let w = (bounds.w * 0.62).min(m.grid * 48.0).round();
        let area = Rect::new((bounds.x - w * (1.0 - v)).round(), bounds.y, w, bounds.h);
        p.canvas.fill_rect(area, p.theme.pal.surface);
        p.canvas.fill_rect(
            Rect::new(area.right(), area.y, m.hairline, area.h),
            p.theme.pal.divider,
        );
        let pad = m.pad;
        // Header: the agent.
        let hh = m.row * 1.15;
        let av = hh * 0.72;
        let av_rect = Rect::new(area.x + pad, area.y + (hh - av) * 0.5, av, av);
        let hermes = self.data.agent_kind() == Some(crate::data::AgentKind::Hermes);
        let face = self
            .avatar
            .as_ref()
            .and_then(|a| a.poster())
            .or_else(|| hermes.then(|| hermes_face(p.theme.mode)).flatten());
        match face {
            // The agent's own picture, as in the chat header.
            Some(img) => p.canvas.draw_image(img, av_rect, av * 0.5, 1.0),
            None => {
                let mascot = p.ui.mascot;
                mascot.draw(p.canvas, p.theme, av_rect, p.now_ms);
            }
        }
        p.line(
            self.data.agent_name(),
            TextRole::Title,
            av_rect.right() + pad * 0.6,
            area.y + hh * 0.5 - m.title * 0.62,
            area.w - av - pad * 3.0,
            p.theme.pal.text,
        );

        // Rows, laid out first, so the list can be scrolled to keep the focused row in view.
        let items = self.panel_items();
        let rowh = m.row;
        let mut ys = Vec::with_capacity(items.len());
        // A gap under the name, so the first row and its focus ring stand clear of it.
        let mut y = pad * 0.7;
        for _ in &items {
            ys.push(y);
            y += rowh;
        }
        let foot = m.row * 0.9;
        let list = Rect::new(area.x, area.y + hh, area.w, area.h - hh - foot);
        let fy = ys.get(focus).copied().unwrap_or(0.0);
        // Keep the focused row inside the list, with a row of context where there is one.
        let scroll = (fy + rowh * 2.0 - list.h)
            .max(0.0)
            .min((y - list.h).max(0.0));
        let clip = p.canvas.push_clip(list);
        let sides = self.data.side_chats();
        let active_chat = self.data.active_chat();
        let asking: Vec<String> = self.data.requests().into_iter().map(|r| r.chat).collect();
        for (i, item) in items.iter().enumerate() {
            let r = Rect::new(
                list.x + pad * 0.5,
                list.y + ys[i] - scroll,
                list.w - pad,
                rowh,
            );
            if r.bottom() < list.y || r.y > list.bottom() {
                continue;
            }
            let (icon, title, here, dot, value): (Icon, &str, bool, bool, &str) = match item {
                PanelItem::Main => {
                    let here = self.active() == Screen::Chat && active_chat == MAIN_CHAT;
                    // A dot when something is waiting for an answer there.
                    let waiting = !here && asking.iter().any(|c| c == MAIN_CHAT);
                    (Icon::Chat, "Main chat", here, waiting, "")
                }
                PanelItem::NewChat => (Icon::Plus, "New chat", false, false, ""),
                PanelItem::Side(s) => {
                    let c = &sides[*s];
                    let here = self.active() == Screen::Chat && c.id == active_chat;
                    let waiting = !here && asking.contains(&c.id);
                    (Icon::Chat, c.title.as_str(), here, c.unread || waiting, "")
                }
            };
            if here {
                // Where the owner is now.
                p.canvas.fill_rrect(r, rowh * 0.3, p.theme.pal.subtle);
            }
            let row = ListRow {
                icon: Some(icon),
                icon_color: (*item == PanelItem::NewChat).then_some(p.theme.pal.accent),
                title,
                subtitle: "",
                chevron: false,
            };
            p.list_row(r, &row, i == focus);
            if dot {
                let d = m.caption * 0.5;
                p.canvas.fill_circle(
                    r.right() - pad - d * 0.5,
                    r.cy(),
                    d * 0.5,
                    p.theme.pal.accent,
                );
            }
            if !value.is_empty() {
                let vw = p.measure(value, TextRole::Caption) + pad;
                let pill = Rect::new(
                    r.right() - pad * 0.6 - vw,
                    r.cy() - m.caption * 0.85,
                    vw,
                    m.caption * 1.7,
                );
                p.canvas.fill_rrect(pill, pill.h * 0.5, p.theme.pal.accent);
                p.line_centered(value, TextRole::Caption, pill, p.theme.pal.on_accent);
            }
        }
        p.canvas.set_clip(clip);
        // The one hint on the screen: where the rest are.
        let kh = m.caption * 1.5;
        let fy = area.bottom() - foot * 0.5;
        let kw = p.keycap(Button::Select, area.x + pad, fy, kh);
        p.line(
            "Show controls",
            TextRole::Caption,
            area.x + pad + kw + pad * 0.5,
            fy - m.caption * 0.65,
            area.w - kw - pad * 2.5,
            p.theme.pal.text_muted,
        );
    }

    /// The command sheet: Hermes's, or our own few as they always were.
    fn render_commands(&mut self, p: &mut Painter, bounds: Rect) {
        let (rows, native) = self.command_rows();
        self.sheet.settle(&rows);
        if !native {
            let labels: Vec<&str> = rows
                .iter()
                .map(|row| match row {
                    commands::Row::Command(c) => c.label.as_str(),
                    _ => "Stop",
                })
                .collect();
            draw_choices(p, bounds, "Tell Hermes", &labels, self.sheet.focus);
            return;
        }
        commands::draw(p, bounds, &mut self.sheet, &rows);
        if self.sheet.typing {
            let kbh = p.keyboard_height();
            let at = bounds.bottom() - self.theme.metrics.hintbar - kbh;
            let kb_rect = Rect::new(bounds.x, at, bounds.w, kbh);
            p.keyboard(kb_rect, &self.kb, &self.sheet.filter);
        }
    }

    /// The buttons of the command sheet (see [`App::handle_commands`]).
    fn command_hints(&self) -> Hints {
        let (rows, native) = self.command_rows();
        if !native {
            return Hints::new()
                .add(Button::A, "Choose")
                .add(Button::B, "Close");
        }
        if self.sheet.typing {
            return self.keyboard_hints("Done");
        }
        let focused = rows.get(self.sheet.focus);
        let a = match focused {
            Some(commands::Row::Stop) => "Stop",
            Some(commands::Row::Command(c)) if c.needs_text => "Add text",
            _ => "Send",
        };
        let b = if self.sheet.filter.is_empty() {
            "Close"
        } else {
            "Clear"
        };
        // The hint strip keeps what fits, in this order: B before the rest.
        let h = Hints::new().add(Button::A, a).add(Button::B, b);
        let h = match focused {
            Some(commands::Row::Command(c)) => {
                let h = h.add(Button::Y, if c.pinned { "Unpin" } else { "Pin" });
                if c.needs_text {
                    h
                } else {
                    h.add(Button::Start, "Add text")
                }
            }
            _ => h,
        };
        h.add(Button::X, "Find")
            .add(Button::L1, "")
            .add(Button::R1, "Tabs")
            .add(Button::L2, "")
            .add(Button::R2, "Page")
    }

    fn hints_for(&self, active: Screen) -> Hints {
        if self.keyboard_open {
            return self.keyboard_hints(if self.renaming.is_some() {
                "Save name"
            } else {
                "Send"
            });
        }
        if !matches!(self.overlay, Overlay::None) {
            return match self.overlay {
                Overlay::Confirm { .. } => Hints::new()
                    .add(Button::A, "Choose")
                    .add(Button::B, "Cancel"),
                Overlay::Welcome => Hints::new().add(Button::A, "Pair").add(Button::B, "Later"),
                Overlay::Profile { .. } | Overlay::Build { .. } => Hints::new()
                    .add(Button::A, "Choose")
                    .add(Button::B, "Close"),
                Overlay::Commands => self.command_hints(),
                Overlay::Provider { .. } => Hints::new()
                    .add(Button::Left, "Choose")
                    .add(Button::A, "Pair")
                    .add(Button::B, "Later"),
                Overlay::Pairing => {
                    if self.data.pairing().is_some_and(|p| {
                        matches!(
                            p.step,
                            crate::data::PairStep::Failed | crate::data::PairStep::TimedOut
                        )
                    }) {
                        Hints::new().add(Button::A, "Retry").add(Button::B, "Back")
                    } else if self.data.pairing().map_or(true, |p| p.step.ended()) {
                        Hints::new().add(Button::A, "Done")
                    } else {
                        Hints::new().add(Button::B, "Stop pairing")
                    }
                }
                Overlay::Panel { focus } => {
                    let h = Hints::new()
                        .add(Button::A, "Open")
                        .add(Button::X, "New chat");
                    let on_side = matches!(self.panel_items().get(focus), Some(PanelItem::Side(_)));
                    if on_side {
                        h.add(Button::Select, "Rename")
                            .add(Button::Y, "Forget")
                            .add(Button::B, "Close")
                    } else {
                        h.add(Button::B, "Close")
                    }
                }
                Overlay::Viewer { index } => {
                    let mut h = Hints::new();
                    if self.viewer_items.len() > 1 {
                        h = h.add(Button::Left, "Next");
                    }
                    if self.viewer_items.get(index).is_some_and(|m| m.is_video) {
                        h = h.add(
                            Button::A,
                            if self.player.is_some() {
                                "Pause"
                            } else if self.clip_paused.is_some() {
                                "Resume"
                            } else {
                                "Play"
                            },
                        );
                    }
                    h.add(
                        Button::B,
                        if self.player.is_some() || self.clip_paused.is_some() {
                            "Stop"
                        } else {
                            "Close"
                        },
                    )
                }
                Overlay::Voice { .. } => Hints::new()
                    .add(
                        self.talk_button.unwrap_or(Button::F1),
                        if self.messages.attaching {
                            "Release to add"
                        } else {
                            "Release to send"
                        },
                    )
                    .add(Button::B, "Discard"),
                _ => Hints::new().add(Button::B, "Cancel"),
            };
        }
        // One vocabulary everywhere: A = Select, B = Back, X = the screen's main extra action,
        // Y = its second, L2/R2 = scroll, Menu = Settings or leave. Only what works is listed.
        match active {
            Screen::Chat => {
                if self.messages.attaching {
                    return Hints::new().add(Button::B, "Cancel");
                }
                let reply = self.messages.has_draft();
                let can_record = !reply
                    || (self.data.agent_kind() == Some(crate::data::AgentKind::Muse)
                        && self.messages.audio.is_none());
                if self.messages.focused().is_some() {
                    let h = Hints::new()
                        .add(Button::Up, "")
                        .add(Button::Down, "Messages")
                        .add(Button::L2, "")
                        .add(Button::R2, "Page")
                        .add(Button::A, "Actions")
                        .add(Button::B, "Newest");
                    let h = if can_record {
                        h.add(
                            Button::R1,
                            if reply {
                                "Hold for audio"
                            } else {
                                "Hold to talk"
                            },
                        )
                    } else {
                        h
                    };
                    return h.add(Button::X, "Type");
                }
                let mut h = Hints::new();
                if self.messages.audio.is_some()
                    && self.chat_request().is_none()
                    && self.data.call().is_none()
                {
                    h = h.add(Button::B, "Remove audio");
                } else if self.chat_scrolled_back() {
                    h = h.add(Button::B, "Newest");
                } else if self.data.active_chat() != MAIN_CHAT {
                    h = h.add(Button::B, "Main chat");
                }
                let h = h;
                // Type (X), Talk (F1) and Send (Start) are labelled on the composer itself.
                let on_call = self.data.call().is_some();
                // Under a request its answers carry their own buttons (B, A and sometimes
                // Y), so those are not also offered here with another meaning.
                let h = if self.chat_request().is_some() {
                    h
                } else {
                    h.add(Button::A, "Select")
                };
                // A Hermes has no calls; it has commands instead (Y), unless a request's
                // answers are using that button.
                let hermes = self.data.agent_kind() == Some(crate::data::AgentKind::Hermes);
                let h = h.add(Button::Left, "Left: chats");
                let h = if on_call || can_record {
                    h.add(
                        Button::R1,
                        if on_call {
                            "Mute"
                        } else if self.messages.has_draft() {
                            "Hold for audio"
                        } else {
                            "Hold to talk"
                        },
                    )
                } else {
                    h
                };
                let h = if hermes {
                    if self.chat_request().is_some() {
                        h
                    } else {
                        h.add(
                            Button::Y,
                            if self.data.can_stop_reply() {
                                "Stop, commands"
                            } else {
                                "Commands"
                            },
                        )
                    }
                } else {
                    h.add(Button::F2, if on_call { "Hang up" } else { "Call" })
                };
                h.add(Button::L2, "")
                    .add(Button::R2, "Scroll")
                    .add(Button::X, "Type")
                    .add(Button::Menu, "Settings, leave")
            }
            Screen::Settings => match self.settings_a_does {
                Some(does) => Hints::new().add(Button::A, does),
                None => Hints::new().add(Button::Left, "Change"),
            }
            .add(Button::L1, "")
            .add(Button::R1, "Page")
            .add(Button::B, "Back")
            .add(Button::Menu, "Close"),
        }
    }

    /// Focuses the first item when nothing valid is focused. The ring is drawn during the frame,
    /// so a focus picked here needs one more frame to show.
    fn ensure_focus(&mut self, ui: &mut Ui) {
        let before = ui.focus.current();
        if ui.focus.ensure() != before {
            self.mark_dirty();
        }
    }

    fn finish_focus_scrolled(&mut self, ui: &mut Ui, key: u64, body: Rect, max_scroll: f32) {
        self.ensure_focus(ui);
        if let Some(id) = ui.focus.current() {
            ui.memory.set(key, id);
        }
        // Bring the focused item into view when focus moves, not on every frame: otherwise an
        // item that stays focused holds the view and the screen cannot be scrolled past it
        // (reading back through a chat with a picture focused).
        let now = ui.focus.current().map(|id| (key, id));
        let moved = now != self.focus_scrolled;
        // While the scroll is still easing to where the last move aimed, keep aiming.
        let settling = self.focus_settling && self.scroll_easing();
        self.focus_scrolled = now;
        self.focus_settling = moved || settling;
        if !self.focus_settling {
            // Scrolled or paged until the focused item left the screen: focus goes to the
            // nearest item still on it, so A never acts on something unseen and the next
            // D-pad press starts from what is in view.
            {
                if let Some(r) = ui.focus.focused_rect() {
                    if r.bottom() < body.y || r.y > body.bottom() {
                        let nearest = ui
                            .focus
                            .items()
                            .iter()
                            .filter(|f| f.rect.bottom() > body.y && f.rect.y < body.bottom())
                            .min_by(|a, b| {
                                let d = |f: &goblin_ui_kit::focus::Focusable| {
                                    (f.rect.cy() - r.cy()).abs()
                                };
                                d(a).total_cmp(&d(b))
                            })
                            .map(|f| f.id);
                        if let Some(id) = nearest {
                            ui.focus.set(id);
                            ui.memory.set(key, id);
                            self.focus_scrolled = Some((key, id));
                            self.mark_dirty();
                        }
                    }
                }
            }
            return;
        }
        let delta = ui.focus.scroll_into_view(body, self.theme.metrics.pad);
        if delta.abs() > 0.5 {
            // The focused item's position was drawn with the eased scroll, so aim from there.
            let old = self.scroll_shown_of(key);
            let s = (old + delta).clamp(0.0, max_scroll);
            // Redraw only if the scroll really moved. A focused item outside the scroll area
            // (e.g. the tab rail) asks for a delta that clamping cancels; marking dirty anyway
            // redrew every idle tick (~18% CPU on the Brick).
            if (s - self.scroll_of(key)).abs() > 0.5 {
                self.set_scroll(key, s);
                if s < max_scroll {
                    self.pin_bottom = None; // focus moved up: the user is reading back
                }
                self.mark_dirty();
            }
        }
    }

    /// Draws the FPS overlay (called by the shell after measuring the frame).
    pub fn draw_fps(&self, canvas: &mut Canvas, ui: &mut Ui, now_ms: u64) {
        if !self.show_fps {
            return;
        }
        let mut p = Painter::new(canvas, ui, &self.theme, now_ms);
        let m = self.theme.metrics;
        let txt = format!(
            "{:.1} ms  {:.0} fps",
            self.frame_ms,
            1000.0 / self.frame_ms.max(0.1)
        );
        let w = p.measure(&txt, TextRole::Caption) + m.pad;
        let r = Rect::new(2.0, 2.0, w, m.caption * 2.0);
        p.canvas
            .fill_rrect(r, m.radius_card * 0.4, Color::BLACK.fade(0.6));
        p.line(
            &txt,
            TextRole::Caption,
            r.x + m.pad * 0.5,
            r.cy() - m.caption * 0.6,
            w,
            Color::WHITE,
        );
    }
}

/// The local time as `h:mm` (12-hour, as the app shows it). Uses the C library's local time so
/// the firmware's time zone applies.
fn local_clock() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    // SAFETY: localtime_r writes only into `tm`, which we own.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&now, &mut tm) }.is_null() {
        return String::new();
    }
    let hour = match tm.tm_hour % 12 {
        0 => 12,
        h => h,
    };
    format!("{hour}:{:02}", tm.tm_min)
}

/// The system volume bar: a pill under the top bar with the output icon, a level bar and the
/// percentage ("Muted" when the mute switch silences it).
fn draw_volume_hud(p: &mut Painter, bounds: Rect, v: goblin_platform::sysvol::SystemVolume) {
    let m = p.m();
    let w = (bounds.w * 0.6).min(m.grid * 44.0);
    let h = m.grid * 5.5;
    let rect = Rect::new(
        bounds.cx() - w * 0.5,
        bounds.y + m.topbar + m.pad * 0.4,
        w,
        h,
    );
    p.canvas.fill_rrect(rect, h * 0.5, p.theme.pal.surface);
    p.canvas
        .stroke_rrect(rect, h * 0.5, m.hairline, p.theme.pal.divider);
    let ic = m.body * 1.3;
    let icon = if v.headphones {
        Icon::Headphones
    } else {
        Icon::Volume
    };
    let colour = if v.audible() {
        p.theme.pal.text
    } else {
        p.theme.pal.text_muted
    };
    p.icon(icon, ic, rect.x + m.pad, rect.cy() - ic * 0.5, colour);
    let label = if !v.audible() {
        "Muted".to_owned()
    } else {
        format!("{}%", v.percent)
    };
    let lw = p.measure("100%", TextRole::Caption);
    p.line(
        &label,
        TextRole::Caption,
        rect.right() - m.pad - lw,
        rect.cy() - m.caption * 0.6,
        lw + 4.0,
        colour,
    );
    let bx = rect.x + m.pad * 1.6 + ic;
    let bw = rect.right() - m.pad * 1.6 - lw - bx;
    let bh = m.grid * 0.9;
    let track = Rect::new(bx, rect.cy() - bh * 0.5, bw, bh);
    p.canvas.fill_rrect(track, bh * 0.5, p.theme.pal.subtle);
    let fill = bw * (v.percent as f32 / 100.0);
    if fill > 0.0 {
        p.canvas.fill_rrect(
            Rect::new(bx, track.y, fill.max(bh), bh),
            bh * 0.5,
            p.theme.pal.accent,
        );
    }
}

/// A small status pill under the top bar.
fn draw_pill(p: &mut Painter, bounds: Rect, icon: Icon, text: &str) {
    let m = p.m();
    let ic = m.body * 1.2;
    let tw = p.measure(text, TextRole::Caption);
    let w = tw + ic + m.pad * 3.0;
    let h = m.grid * 5.0;
    let rect = Rect::new(
        bounds.cx() - w * 0.5,
        bounds.y + m.topbar + m.pad * 0.4,
        w,
        h,
    );
    p.canvas.fill_rrect(rect, h * 0.5, p.theme.pal.surface);
    p.canvas
        .stroke_rrect(rect, h * 0.5, m.hairline, p.theme.pal.divider);
    p.icon(
        icon,
        ic,
        rect.x + m.pad,
        rect.cy() - ic * 0.5,
        p.theme.pal.accent,
    );
    p.line(
        text,
        TextRole::Caption,
        rect.x + m.pad * 2.0 + ic,
        rect.cy() - m.caption * 0.6,
        tw + 4.0,
        p.theme.pal.text,
    );
}

/// The settings value (`appearance.avatar_size`) for an avatar size.
fn avatar_id(a: AvatarSize) -> &'static str {
    match a {
        AvatarSize::Hidden => "hidden",
        AvatarSize::Small => "small",
        AvatarSize::Medium => "medium",
        AvatarSize::Large => "large",
        AvatarSize::ExtraLarge => "xl",
    }
}

/// A card of buttons and what each does: the controls sheet.
fn draw_button_list(p: &mut Painter, bounds: Rect, title: &str, rows: &[(Button, String, bool)]) {
    let m = p.m();
    p.scrim(bounds);
    let pad = m.pad * 1.5;
    let kh = m.body * 1.35;
    let rowh = m.row * 0.9;
    let key_w = rows
        .iter()
        .map(|(b, _, _)| p.keycap_width(*b, kh))
        .fold(0.0f32, f32::max);
    let label_w = rows
        .iter()
        .map(|(_, l, _)| p.measure(l, TextRole::Body))
        .fold(0.0f32, f32::max);
    let head = if title.is_empty() { 0.0 } else { m.title * 1.7 };
    let w = (pad * 2.0 + key_w + pad * 0.7 + label_w).max(m.grid * 30.0);
    let h = pad * 1.6 + head + rowh * rows.len() as f32;
    let card = bounds.centered(w.min(bounds.w - m.pad * 2.0), h.min(bounds.h - m.pad * 2.0));
    let pal = p.theme.pal;
    p.canvas.fill_rrect(card, m.radius_card, pal.surface);
    let mut y = card.y + pad * 0.8;
    if !title.is_empty() {
        p.line(
            title,
            TextRole::Title,
            card.x + pad,
            y,
            card.w - pad * 2.0,
            pal.text,
        );
        y += head;
    }
    for (button, label, danger) in rows {
        let cy = y + rowh * 0.5;
        // Keys right-aligned in their column, so the labels line up.
        let kw = p.keycap_width(*button, kh);
        p.keycap(*button, card.x + pad + key_w - kw, cy, kh);
        p.line(
            label,
            TextRole::Body,
            card.x + pad + key_w + pad * 0.7,
            cy - m.body * 0.65,
            card.w - pad * 2.7 - key_w,
            if *danger { pal.danger } else { pal.text },
        );
        y += rowh;
    }
}

/// How long a request's buttons wait after it appears before they answer.
const REQUEST_GUARD_MS: u64 = 700;

/// What the sheet for something Muse built offers, in order. One that is waiting offers
/// Install only where the sheet showed all of it; else it can only be turned down.
fn build_actions(
    item: &goblin_ipc::types::BuildItem,
    whole: bool,
) -> &'static [(&'static str, bool)] {
    match (item.state == goblin_ipc::types::BuildState::Pending, whole) {
        (true, true) => &[("Install", false), ("No", true)],
        (true, false) => &[("No", true)],
        (false, _) => &[("Remove", true)],
    }
}

/// The sheet for something Muse built: what it is and what it runs, then what can be done.
/// Returns whether it showed all of it: every line of the heading, the description and
/// what it runs, each laid out as written (as a request's card lays it out) and each
/// character one the screen shows. A sheet never grows past the screen; one that cannot
/// show it all leaves off whole lines, says so, and offers no Install.
fn draw_build_sheet(
    p: &mut Painter,
    bounds: Rect,
    item: &goblin_ipc::types::BuildItem,
    focus: usize,
    armed: bool,
) -> bool {
    use goblin_ipc::types::{BuildKind, BuildState};
    let m = p.m();
    p.scrim(bounds);
    let pad = m.pad * 1.5;
    let w = (bounds.w * 0.8).min(m.grid * 58.0);
    let inner = w - pad * 2.0;
    let pending = item.state == BuildState::Pending;
    let kind = match item.kind {
        BuildKind::Tool => "Tool",
        BuildKind::App => "App",
        BuildKind::Game => "Game",
    };
    // A tool's name is the command Muse will call: say it when the title differs.
    let called = if item.kind == BuildKind::Tool && item.title != item.name {
        format!("Command {} \u{b7} ", item.name)
    } else {
        String::new()
    };
    // One space on each side of a dot: a line carried over at several is not whole.
    let facts = format!(
        "{called}Runs {} \u{b7} {}",
        item.command_line(),
        item.files_text()
    );
    let heading = if pending {
        format!("Install \u{201c}{}\u{201d}?", item.title)
    } else {
        item.title.clone()
    };
    let (title, body, caption) = (TextRole::Title, TextRole::Body, TextRole::Caption);
    let (head_n, head_line, head_lost) = p.lines_needed(&heading, title, inner);
    let (desc_n, line, desc_lost) = p.lines_needed(&item.description, body, inner);
    let (facts_n, small, facts_lost) = p.lines_needed(&facts, caption, inner);
    let readable = [&heading, &item.description, &facts]
        .into_iter()
        .all(|t| screens::reads_as_written(&mut p.ui.text, t));
    let note = |whole: bool| match (pending, whole) {
        (_, false) => screens::NOT_WHOLE,
        (true, true) => "Once it runs, nothing here holds it back.",
        (false, true) => "",
    };
    let note_h = |p: &mut Painter, whole: bool| match note(whole) {
        "" => 0.0,
        note => m.caption * 0.8 + p.paragraph_height(note, caption, inner),
    };
    // Everything but the lines of the heading, the description and the facts.
    let frame = |p: &mut Painter, whole: bool| {
        pad * 2.0
            + m.title * 1.6
            + m.body * 1.7
            + m.body * 0.6
            + m.caption * 1.8
            + m.row * build_actions(item, whole).len() as f32
            + note_h(p, whole)
    };
    let lines_h = |head: usize, desc: usize, facts: usize| {
        head.saturating_sub(1) as f32 * head_line
            + desc as f32 * line
            + facts.saturating_sub(1) as f32 * small
    };
    let room = bounds.h - m.pad * 2.0;
    let whole = !(head_lost || desc_lost || facts_lost)
        && readable
        && frame(p, true) + lines_h(head_n, desc_n, facts_n) <= room;
    let [head_n, desc_n, facts_n] = if whole {
        [head_n, desc_n, facts_n]
    } else {
        // The heading has its first line; then the heading, what it runs and the
        // description take the whole lines there is room for, in that order.
        let fit = |left: f32, per: f32, most: usize| ((left / per).max(0.0) as usize).min(most);
        let mut left = room - frame(p, false) - lines_h(1, 0, 1);
        let head = 1 + fit(left, head_line, head_n.saturating_sub(1));
        left -= (head - 1) as f32 * head_line;
        let facts = (1 + fit(left, small, facts_n.saturating_sub(1))).min(facts_n);
        left -= facts.saturating_sub(1) as f32 * small;
        [head, fit(left, line, desc_n), facts]
    };
    let actions = build_actions(item, whole);
    let h = frame(p, whole) + lines_h(head_n, desc_n, facts_n);
    let card = bounds.centered(w, h.min(room));
    let pal = p.theme.pal;
    p.canvas.fill_rrect(card, m.radius_card, pal.surface);
    let x = card.x + pad;
    let mut y = card.y + pad;
    p.paragraph_lines(&heading, title, x, y, inner, pal.text, head_n);
    y += m.title * 1.6 + head_n.saturating_sub(1) as f32 * head_line;
    p.line(kind, body, x, y, inner, pal.text_muted);
    y += m.body * 1.7;
    p.paragraph_lines(&item.description, body, x, y, inner, pal.text, desc_n);
    y += desc_n as f32 * line + m.body * 0.6;
    p.paragraph_lines(&facts, caption, x, y, inner, pal.text_muted, facts_n);
    y += m.caption * 1.8 + facts_n.saturating_sub(1) as f32 * small;
    for (i, (label, danger)) in actions.iter().enumerate() {
        let r = Rect::new(card.x + pad * 0.5, y, w - pad, m.row);
        if i == focus {
            p.canvas
                .fill_rrect(r, m.radius_card * 0.6, pal.subtle_strong);
        }
        let text = if armed && i == focus {
            "Press A again"
        } else {
            label
        };
        let color = if *danger { pal.danger } else { pal.text };
        p.line(
            text,
            TextRole::Body,
            r.x + pad * 0.5,
            r.cy() - m.body * 0.65,
            r.w - pad,
            color,
        );
        y += m.row;
    }
    p.paragraph(
        note(whole),
        caption,
        x,
        y + m.caption * 0.8,
        inner,
        pal.text_muted,
    );
    whole
}

fn draw_profile_sheet(
    p: &mut Painter,
    bounds: Rect,
    entry: &crate::data::ProfileEntry,
    focus: usize,
    armed: Option<usize>,
) {
    let m = p.m();
    let actions = profile_actions(entry);
    p.scrim(bounds);
    let pad = m.pad * 1.5;
    let w = (bounds.w * 0.64).min(m.grid * 46.0);
    let rowh = m.row;
    let head = m.title * 1.6 + m.body * 1.8;
    let h = pad * 1.6 + head + rowh * actions.len() as f32;
    let card = bounds.centered(w, h);
    p.canvas
        .fill_rrect(card, m.radius_card, p.theme.pal.surface);
    let inner = w - pad * 2.0;
    p.line(
        &entry.name,
        TextRole::Title,
        card.x + pad,
        card.y + pad,
        inner,
        p.theme.pal.text,
    );
    p.line(
        screens::profile_state(entry),
        TextRole::Body,
        card.x + pad,
        card.y + pad + m.title * 1.6,
        inner,
        p.theme.pal.text_muted,
    );
    let mut y = card.y + pad + head;
    for (i, (action, label)) in actions.iter().enumerate() {
        let r = Rect::new(card.x + pad * 0.5, y, w - pad, rowh);
        let danger = matches!(action, ProfileAction::Unpair | ProfileAction::Delete);
        if i == focus {
            p.canvas
                .fill_rrect(r, m.radius_card * 0.6, p.theme.pal.subtle_strong);
        }
        let text = if armed == Some(i) {
            "Press A again"
        } else {
            label
        };
        let color = if danger {
            p.theme.pal.danger
        } else {
            p.theme.pal.text
        };
        p.line(
            text,
            TextRole::Body,
            r.x + pad * 0.5,
            r.cy() - m.body * 0.65,
            r.w - pad,
            color,
        );
        y += rowh;
    }
}

/// Which kind of agent to pair a profile with: each with its picture, side by side.
fn draw_provider(p: &mut Painter, bounds: Rect, profile: &str, focus: u8) {
    let m = p.m();
    p.scrim(bounds);
    let pad = m.pad * 1.5;
    let w = (bounds.w * 0.78).min(m.grid * 56.0);
    let tile_w = (w - pad * 3.0) * 0.5;
    let face = (tile_w * 0.5).min(bounds.h * 0.24).round();
    let tile_h = face + m.body * 2.2 + pad * 1.4;
    let card = bounds.centered(w, pad * 2.0 + m.title * 2.0 + tile_h);
    p.canvas
        .fill_rrect(card, m.radius_card, p.theme.pal.surface);
    p.line(
        &format!("Pair \u{201c}{profile}\u{201d} with"),
        TextRole::Title,
        card.x + pad,
        card.y + pad,
        w - pad * 2.0,
        p.theme.pal.text,
    );
    let y = card.y + pad + m.title * 2.0;
    for (i, label) in ["Muse", "Hermes Agent"].into_iter().enumerate() {
        let tile = Rect::new(card.x + pad + (tile_w + pad) * i as f32, y, tile_w, tile_h);
        let radius = m.radius_card * 0.6;
        let chosen = usize::from(focus) == i;
        let fill = if chosen {
            p.theme.pal.subtle_strong
        } else {
            p.theme.pal.subtle
        };
        p.canvas.fill_rrect(tile, radius, fill);
        let pic = Rect::new(tile.cx() - face * 0.5, tile.y + pad * 0.7, face, face);
        match (i, muse_mark(), hermes_face(p.theme.mode)) {
            (0, Some(img), _) => p.canvas.draw_image(img, pic, 0.0, 1.0),
            (1, _, Some(img)) => p.canvas.draw_image(img, pic, face * 0.5, 1.0),
            _ => {
                let mascot = p.ui.mascot;
                mascot.draw(p.canvas, p.theme, pic, p.now_ms);
            }
        }
        let name = Rect::new(tile.x, pic.bottom() + pad * 0.2, tile.w, m.body * 2.2);
        p.line_centered(label, TextRole::Body, name, p.theme.pal.text);
        if chosen {
            p.focus_ring(tile, radius);
        }
    }
}

/// The keys that type into `text`, as on every keyboard here: A the focused key, X deletes,
/// Y a space, L1 shift, R1 symbols, and the pad moves over the keys.
///
/// Select swaps the keys for a cursor in the text: the pad moves it (up to the start, down
/// to the end), what is typed and deleted lands at it, and A goes back to the keys. In the
/// cursor L2 asks to clear the field and a second L2 does it; any other press calls it off.
fn type_key(kb: &mut KeyboardState, text: &mut String, ev: InputEvent) {
    use goblin_ui_kit::widgets::KeyAction;
    if kb.clear_armed {
        if ev.just_pressed(Button::L2) {
            kb.clear(text);
        } else if ev.phase == Phase::Press {
            kb.clear_armed = false;
        }
        return;
    }
    if ev.just_pressed(Button::Select) {
        kb.editing = !kb.editing;
    } else if ev.just_pressed(Button::L2) {
        kb.clear_armed = kb.editing;
    } else if ev.pressed(Button::X) {
        kb.erase(text);
    } else if ev.just_pressed(Button::Y) {
        kb.insert(text, ' ');
    } else if ev.just_pressed(Button::L1) {
        kb.toggle_case();
    } else if ev.just_pressed(Button::R1) {
        kb.toggle_symbols();
    } else if let Some(d) = [Button::Up, Button::Down, Button::Left, Button::Right]
        .into_iter()
        .find(|d| ev.pressed(*d))
    {
        if kb.editing {
            kb.move_cursor(text, d);
        } else {
            kb.navigate(d);
        }
    } else if ev.just_pressed(Button::A) {
        if kb.editing {
            kb.editing = false;
            return;
        }
        match kb.action() {
            KeyAction::Char(c) => {
                kb.insert(text, c);
                // One capital, then back to lower case (as phone keyboards do).
                if kb.layer == goblin_ui_kit::widgets::KeyboardLayer::Upper {
                    kb.toggle_case();
                }
            }
            KeyAction::Space => kb.insert(text, ' '),
            _ => {}
        }
    }
}

/// A short list to choose from, under a title.
fn draw_choices(p: &mut Painter, bounds: Rect, title: &str, rows: &[&str], focus: usize) {
    let m = p.m();
    p.scrim(bounds);
    let pad = m.pad * 1.5;
    let w = (bounds.w * 0.7).min(m.grid * 50.0);
    let rowh = (m.row * 0.86).min((bounds.h * 0.8 - pad * 1.6 - m.title * 1.8) / rows.len() as f32);
    let head = m.title * 1.8;
    let card = bounds.centered(w, pad * 1.6 + head + rowh * rows.len() as f32);
    p.canvas
        .fill_rrect(card, m.radius_card, p.theme.pal.surface);
    p.line(
        title,
        TextRole::Title,
        card.x + pad,
        card.y + pad,
        w - pad * 2.0,
        p.theme.pal.text,
    );
    let mut y = card.y + pad + head;
    for (i, label) in rows.iter().enumerate() {
        let r = Rect::new(card.x + pad * 0.5, y, w - pad, rowh);
        if i == focus {
            p.canvas
                .fill_rrect(r, m.radius_card * 0.6, p.theme.pal.subtle_strong);
        }
        p.line(
            label,
            TextRole::Body,
            r.x + pad * 0.5,
            r.cy() - m.body * 0.65,
            r.w - pad,
            p.theme.pal.text,
        );
        y += rowh;
    }
}

/// The step before pairing for a profile with no SDK token: a code to scan that opens a
/// page on this handheld, where the token is pasted.
fn draw_token_step(p: &mut Painter, bounds: Rect, view: &crate::data::PairingView) {
    let m = p.m();
    p.scrim(bounds);
    let pad = m.pad * 1.5;
    let url = view.detail.as_str();
    let qr = (bounds.h * 0.42).min(m.grid * 26.0).round();
    let w = (bounds.w * 0.78).min(m.grid * 56.0);
    let h = pad * 2.0 + m.title * 2.0 + qr;
    let card = bounds.centered(w, h);
    let pal = p.theme.pal;
    p.canvas.fill_rrect(card, m.radius_card, pal.surface);
    let x = card.x + pad;
    let mut y = card.y + pad;
    p.line(
        &format!(
            "Pair \u{201c}{}\u{201d} with {}",
            view.profile,
            if view.hermes { "Hermes" } else { "Muse" }
        ),
        TextRole::Title,
        x,
        y,
        w - pad * 2.0,
        pal.text,
    );
    y += m.title * 2.0;
    // The code to scan: always dark on white, with a quiet border, so a phone reads it in
    // either theme.
    let tile = Rect::new(x, y, qr, qr);
    p.canvas
        .fill_rrect(tile, m.radius_card * 0.4, goblin_ui_kit::Color::WHITE);
    if let Ok(code_matrix) = qrcode::QrCode::new(url.as_bytes()) {
        let n = code_matrix.width();
        let cell = ((qr - m.pad) / n as f32).floor().max(1.0);
        let side = cell * n as f32;
        let (ox, oy) = (
            (tile.x + (qr - side) * 0.5).round(),
            (tile.y + (qr - side) * 0.5).round(),
        );
        let dark = goblin_ui_kit::Color::rgb(0, 0, 0);
        for (i, module) in code_matrix.to_colors().into_iter().enumerate() {
            if module == qrcode::Color::Dark {
                let (cx, cy) = ((i % n) as f32, (i / n) as f32);
                p.canvas
                    .fill_rect(Rect::new(ox + cx * cell, oy + cy * cell, cell, cell), dark);
            }
        }
    }
    let tx = tile.right() + pad;
    let tw = card.right() - pad - tx;
    let mut ty = y;
    // What to do next is on the page the code opens, not here as well.
    ty += p.paragraph(
        "Scan with your phone to go on.",
        TextRole::Caption,
        tx,
        ty,
        tw,
        pal.text,
    );
    ty += m.body * 0.5;
    ty += p.paragraph(
        "Phone and handheld on the same network.",
        TextRole::Caption,
        tx,
        ty,
        tw,
        pal.text_muted,
    );
    ty += m.body * 0.5;
    p.paragraph(
        url.trim_start_matches("http://").trim_end_matches('/'),
        TextRole::Caption,
        tx,
        ty,
        tw,
        pal.text_muted,
    );
}

fn draw_pairing(p: &mut Painter, bounds: Rect, view: &crate::data::PairingView) {
    use crate::data::PairStep;
    if view.step == PairStep::Token {
        draw_token_step(p, bounds, view);
        return;
    }
    // With a Hermes there is only the page: before it, getting ready; after it, how it went.
    let waiting_for_app = !view.step.ended() && !view.hermes;
    let m = p.m();
    p.scrim(bounds);
    let pad = m.pad * 1.5;
    let w = (bounds.w * 0.78).min(m.grid * 56.0);
    let needs_token = view.step == PairStep::Failed && view.detail.starts_with("No SDK token");
    let h = if needs_token {
        m.title * 2.0 + m.body * 9.5 + pad * 2.0
    } else if !waiting_for_app {
        m.title * 2.0 + m.body * 7.5 + pad * 2.0
    } else {
        m.title * 2.0 + m.body * 9.0 + m.row * 1.15 + pad * 2.0
    };
    let card = bounds.centered(w, h);
    p.canvas
        .fill_rrect(card, m.radius_card, p.theme.pal.surface);
    let inner = w - pad * 2.0;
    let mut y = card.y + pad;
    p.line(
        &format!("Pair \u{201c}{}\u{201d}", view.profile),
        TextRole::Title,
        card.x + pad,
        y,
        inner,
        p.theme.pal.text,
    );
    y += m.title * 2.0;
    let (state, color) = match view.step {
        PairStep::Opening | PairStep::Token => ("Getting ready…", p.theme.pal.text_muted),
        PairStep::Connecting => ("Connecting…", p.theme.pal.text_muted),
        PairStep::Waiting => ("Waiting for the app", p.theme.pal.text_muted),
        PairStep::Connected => ("Connected", p.theme.pal.accent),
        PairStep::Confirmed => ("Confirmed", p.theme.pal.accent),
        PairStep::Checking => ("Checking…", p.theme.pal.accent),
        PairStep::Done => ("Paired", p.theme.pal.accent),
        PairStep::Failed if needs_token => ("SDK token needed", p.theme.pal.text),
        PairStep::Failed => ("Pairing failed", p.theme.pal.danger),
        PairStep::Cancelled => ("Pairing stopped", p.theme.pal.text_muted),
        PairStep::TimedOut => ("Timed out", p.theme.pal.text_muted),
    };
    if waiting_for_app {
        let steps = "Muse: Settings → Devices. Enable Developer mode, then tap +. Choose:";
        y += p.paragraph(
            steps,
            TextRole::Body,
            card.x + pad,
            y,
            inner,
            p.theme.pal.text,
        );
        y += m.body * 0.9;
        let name = if view.ble_name.is_empty() {
            "…"
        } else {
            &view.ble_name
        };
        let pill = Rect::new(card.x + pad, y, inner, m.row * 1.15);
        p.canvas
            .fill_rrect(pill, m.radius_card * 0.6, p.theme.pal.subtle_strong);
        p.line_centered(name, TextRole::Title, pill, p.theme.pal.text);
        y += pill.h + m.body * 1.1;
    }
    p.line(state, TextRole::Body, card.x + pad, y, inner, color);
    y += m.body * 1.9;
    let note = match view.step {
        // The line above already says a token is missing; show what to do about it.
        PairStep::Failed if needs_token => view
            .detail
            .split_once(". ")
            .map_or(view.detail.as_str(), |(_, rest)| rest),
        PairStep::Failed => view.detail.as_str(),
        PairStep::Done => "",
        PairStep::Confirmed => "Choose the handheld’s current network in Muse.",
        s if s.ended() => "",
        _ if view.hermes => "",
        _ => "Can\u{2019}t connect? Tap Connect again.",
    };
    if !note.is_empty() {
        // The way to get a token is the thing to read, not a footnote.
        let (role, color) = if needs_token {
            (TextRole::Body, p.theme.pal.text)
        } else {
            (TextRole::Caption, p.theme.pal.text_muted)
        };
        p.paragraph(note, role, card.x + pad, y, inner, color);
    }
}

/// A cheap identity for a picture: its size and a spread of its pixels.
fn image_key(img: &goblin_ui_kit::Image) -> u64 {
    let px = img.pixels();
    let step = (px.len() / 257).max(1);
    let sample: Vec<u32> = px.iter().step_by(step).copied().collect();
    goblin_ui_kit::widgets::sprite_key(&(img.w, img.h, sample))
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    #[test]
    fn a_profile_sheet_offers_what_its_agent_allows() {
        use crate::data::{AgentKind, ProfileEntry};
        let labels = |paired, active, agent| -> Vec<&'static str> {
            profile_actions(&ProfileEntry {
                profile_ref: None,
                pairing_ref: None,
                name: "p".into(),
                active,
                paired,
                agent,
            })
            .into_iter()
            .map(|(_, label)| label)
            .collect()
        };
        // No agent yet: pairing first, and nothing to unpair.
        assert_eq!(
            labels(false, false, None),
            [
                "Pair with an agent",
                "Switch to this profile",
                "Rename",
                "Delete"
            ]
        );
        // A Hermes link is spent: it is unpaired, not paired again.
        assert_eq!(
            labels(true, true, Some(AgentKind::Hermes)),
            ["Rename", "Unpair"]
        );
        assert_eq!(
            labels(true, true, Some(AgentKind::Muse)),
            ["Pair again", "Rename", "Unpair"]
        );
    }

    #[test]
    fn clock_changes_once_per_new_text() {
        let mut app = App::new(Theme::new(Mode::Light, 2.0));
        assert!(app.update_clock("7:58".into()));
        assert!(!app.update_clock("7:58".into()));
        assert!(app.update_clock("7:59".into()));
        assert!(!app.update_clock("7:59".into()));
        assert!(app.update_clock("8:00".into()));
    }
}

#[cfg(test)]
mod history_sprite_tests {
    use super::*;

    #[test]
    fn history_redraw_discards_the_first_pass_placements() {
        let mut app = App::new(Theme::new(Mode::Light, 2.0));
        app.reduce_motion = true;
        app.force_screen("chat");
        let mut ui = Ui::new().unwrap();
        let mut canvas = Canvas::new(1024, 768);
        for _ in 0..3 {
            app.render(&mut canvas, &mut ui, 1000);
        }
        ui.sprites.begin(true, app.sprite_salt());
        let key = Screen::Chat.key();
        app.set_scroll(key, 0.0);
        app.scroll_shown.clear();
        app.pin_bottom = None;
        app.hold_view = Some(app.content_h_of(key) - 100.0);
        app.render(&mut canvas, &mut ui, 1000);
        let first = ui.sprites.placed.clone();
        ui.sprites.begin(true, app.sprite_salt());
        app.render(&mut canvas, &mut ui, 1000);
        assert_eq!(first, ui.sprites.placed);
    }
}

#[cfg(test)]
mod note_input_tests {
    use super::*;
    use crate::data::{ConsentKind, DataProvider, DeviceStatus, MockProvider, SideChat, Turn};
    use std::{cell::RefCell, rc::Rc};

    struct Probe {
        mock: MockProvider,
        stopped: Rc<RefCell<Vec<bool>>>,
        /// A Hermes with a reply under way, and how often it was told to stop.
        replying: Option<Rc<RefCell<u32>>>,
        sent: Rc<RefCell<Vec<String>>>,
        /// How notes the daemon sent by itself ended, for the app to take one at a time.
        ends: Rc<RefCell<Vec<crate::data::NoteEnd>>>,
        /// What was asked of the provider on the way out, in order.
        log: Rc<RefCell<Vec<&'static str>>>,
        /// The requests waiting, as the daemon lists them.
        cards: Rc<RefCell<Vec<goblin_ipc::types::RequestView>>>,
        /// The card each message and note was said to answer, in order.
        seen: Rc<RefCell<Vec<Option<String>>>>,
    }
    impl DataProvider for Probe {
        fn agent_name(&self) -> &str {
            &self.mock.name
        }
        fn main_chat(&self) -> &[Turn] {
            &self.mock.chat
        }
        fn side_chats(&self) -> &[SideChat] {
            &self.mock.sides
        }
        fn unseen_notices(&self) -> bool {
            false
        }
        fn status(&self) -> &DeviceStatus {
            &self.mock.device
        }
        fn consent(&self) -> goblin_ipc::types::Consent {
            self.mock.consent
        }
        fn send_user(&mut self, text: &str, request: Option<&str>) -> Result<(), String> {
            self.sent.borrow_mut().push(text.to_owned());
            self.seen.borrow_mut().push(request.map(str::to_owned));
            Ok(())
        }
        fn requests(&self) -> Vec<goblin_ipc::types::RequestView> {
            self.cards.borrow().clone()
        }
        fn ptt_start(&mut self, request: Option<&str>) -> Result<(), String> {
            self.seen.borrow_mut().push(request.map(str::to_owned));
            Ok(())
        }
        fn open_chat(&mut self, _: &str) {}
        fn new_side_chat(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn set_consent(&mut self, _: ConsentKind, _: bool) -> Result<(), String> {
            Ok(())
        }
        fn mark_notices_seen(&mut self) {}
        fn pump(&mut self, _: u64) -> bool {
            false
        }
        fn agent_busy(&self) -> bool {
            false
        }
        fn agent_kind(&self) -> Option<crate::data::AgentKind> {
            self.replying
                .as_ref()
                .map(|_| crate::data::AgentKind::Hermes)
        }
        fn can_stop_reply(&self) -> bool {
            self.replying.is_some()
        }
        fn stop_reply(&mut self) -> Result<(), String> {
            if let Some(told) = &self.replying {
                *told.borrow_mut() += 1;
            }
            Ok(())
        }
        fn ptt_stop(&mut self, cancel: bool) -> Result<(), String> {
            self.stopped.borrow_mut().push(cancel);
            self.log.borrow_mut().push("note");
            Ok(())
        }
        fn take_self_sent_result(&mut self) -> Option<crate::data::NoteEnd> {
            self.ends.borrow_mut().pop()
        }
        #[cfg(feature = "live-video")]
        fn call_start(&mut self) -> Result<(), String> {
            self.mock.call_start()
        }
        #[cfg(feature = "live-video")]
        fn call(&self) -> Option<crate::data::CallView> {
            self.mock.call()
        }
        #[cfg(feature = "live-video")]
        fn video_frame(&self) -> Option<std::sync::Arc<crate::live_video::Frame>> {
            self.mock
                .call()
                .map(|_| crate::live_video::Frame::synthetic_picture())
        }
        fn call_end(&mut self) {
            self.mock.call_end();
            self.log.borrow_mut().push("call");
        }
        fn shutdown_daemon(&mut self) {
            self.log.borrow_mut().push("daemon");
        }
    }

    type Log = Rc<RefCell<Vec<&'static str>>>;

    fn app_and_log() -> (App, Rc<RefCell<Vec<bool>>>, Ui, Log) {
        let stopped = Rc::new(RefCell::new(Vec::new()));
        let log = Log::default();
        let mut app = App::with_provider(
            Theme::new(Mode::Light, 2.0),
            Box::new(Probe {
                mock: MockProvider::new(),
                stopped: stopped.clone(),
                replying: None,
                sent: Default::default(),
                ends: Default::default(),
                log: log.clone(),
                cards: Default::default(),
                seen: Default::default(),
            }),
        );
        app.force_screen("chat");
        (app, stopped, Ui::new().unwrap(), log)
    }

    fn app() -> (App, Rc<RefCell<Vec<bool>>>, Ui) {
        let (app, stopped, ui, _) = app_and_log();
        (app, stopped, ui)
    }

    /// Presses a button, and draws the frame that follows (focus lives in what was drawn).
    fn press(app: &mut App, ui: &mut Ui, canvas: &mut Canvas, button: Button) {
        app.handle(
            InputEvent {
                button,
                phase: Phase::Press,
            },
            ui,
        );
        app.render(canvas, ui, 1000);
    }

    fn send(app: &mut App, ui: &mut Ui, button: Button, phase: Phase) {
        app.handle(InputEvent { button, phase }, ui);
    }

    /// An app with the keyboard up over `text`.
    fn typing(text: &str) -> (App, Ui) {
        let (mut app, _, ui) = app();
        app.composer = text.into();
        app.keyboard_open = true;
        app.kb = KeyboardState::default();
        (app, ui)
    }

    #[test]
    fn x_taps_delete_one_and_a_hold_repeats_until_release() {
        let (mut app, mut ui) = typing("abcdef");
        send(&mut app, &mut ui, Button::X, Phase::Press);
        assert_eq!(app.composer, "abcde");
        send(&mut app, &mut ui, Button::X, Phase::Hold);
        assert_eq!(app.composer, "abcde", "the hold alone deletes nothing");
        for _ in 0..2 {
            send(&mut app, &mut ui, Button::X, Phase::Repeat);
        }
        assert_eq!(app.composer, "abc");
        send(
            &mut app,
            &mut ui,
            Button::X,
            Phase::Release { was_hold: true },
        );
        send(&mut app, &mut ui, Button::X, Phase::Repeat);
        assert_eq!(
            app.composer, "abc",
            "a late repeat after the release is ignored"
        );
    }

    #[test]
    fn erasing_a_reply_keeps_its_recording() {
        let (mut app, mut ui) = typing("ab");
        app.messages.audio = Some("take".into());
        send(&mut app, &mut ui, Button::X, Phase::Press);
        send(&mut app, &mut ui, Button::X, Phase::Repeat);
        assert!(app.composer.is_empty());
        assert_eq!(app.messages.audio.as_deref(), Some("take"));
        assert!(app.keyboard_open);
    }

    #[test]
    fn leaving_the_keyboard_mid_hold_stops_the_deleting() {
        let (mut app, mut ui) = typing("abcdef");
        send(&mut app, &mut ui, Button::X, Phase::Press);
        send(&mut app, &mut ui, Button::B, Phase::Press);
        assert!(!app.keyboard_open);
        send(&mut app, &mut ui, Button::X, Phase::Repeat);
        assert_eq!(app.composer, "abcde");
        // Opened again while X is still down: that press did not begin there.
        app.keyboard_open = true;
        send(&mut app, &mut ui, Button::X, Phase::Repeat);
        assert_eq!(app.composer, "abcde");
    }

    #[test]
    fn x_repeats_nowhere_but_on_a_keyboard() {
        let (mut app, _, mut ui) = app();
        app.composer = "abc".into();
        // The press that may open the keyboard, held on: it deletes nothing.
        send(&mut app, &mut ui, Button::X, Phase::Press);
        for _ in 0..3 {
            send(&mut app, &mut ui, Button::X, Phase::Repeat);
        }
        assert_eq!(app.composer, "abc");
    }

    #[test]
    fn the_cursor_edits_in_the_middle_and_returns_to_the_keys() {
        let (mut app, mut ui) = typing("a😀cd");
        send(&mut app, &mut ui, Button::Select, Phase::Press);
        assert!(app.kb.editing);
        for _ in 0..2 {
            send(&mut app, &mut ui, Button::Left, Phase::Press);
        }
        send(&mut app, &mut ui, Button::X, Phase::Press);
        assert_eq!(app.composer, "acd");
        send(&mut app, &mut ui, Button::A, Phase::Press);
        assert!(!app.kb.editing, "A goes back to the keys");
        assert_eq!(app.composer, "acd");
        send(&mut app, &mut ui, Button::A, Phase::Press);
        assert_eq!(app.composer, "aqcd", "typing lands at the cursor");
        send(&mut app, &mut ui, Button::Select, Phase::Press);
        send(&mut app, &mut ui, Button::B, Phase::Press);
        assert!(
            app.keyboard_open && !app.kb.editing,
            "B leaves the cursor first"
        );
    }

    #[test]
    fn clearing_the_field_takes_two_deliberate_presses() {
        let (mut app, mut ui) = typing("hello");
        send(&mut app, &mut ui, Button::L2, Phase::Press);
        assert_eq!(app.composer, "hello", "L2 on the keys does nothing");
        send(&mut app, &mut ui, Button::Select, Phase::Press);
        send(&mut app, &mut ui, Button::L2, Phase::Press);
        send(&mut app, &mut ui, Button::L2, Phase::Repeat);
        assert_eq!(app.composer, "hello", "a held L2 does not confirm");
        send(&mut app, &mut ui, Button::Y, Phase::Press);
        assert_eq!(app.composer, "hello", "another button calls it off");
        send(&mut app, &mut ui, Button::L2, Phase::Press);
        send(&mut app, &mut ui, Button::Start, Phase::Press);
        assert!(
            app.keyboard_open && app.composer == "hello",
            "Start neither sends nor clears"
        );
        send(&mut app, &mut ui, Button::L2, Phase::Press);
        send(&mut app, &mut ui, Button::L2, Phase::Press);
        assert!(app.composer.is_empty() && app.keyboard_open);
    }

    #[test]
    fn cancelling_a_rename_brings_the_saved_draft_back() {
        let (mut app, _, mut ui) = app();
        app.composer = "saved draft".into();
        let draft = std::mem::replace(&mut app.composer, "Work".into());
        app.renaming = Some((RenameTarget::Profile("Work".into()), draft));
        app.keyboard_open = true;
        app.kb = KeyboardState::default();
        send(&mut app, &mut ui, Button::Select, Phase::Press);
        send(&mut app, &mut ui, Button::L2, Phase::Press);
        send(&mut app, &mut ui, Button::L2, Phase::Press);
        assert!(app.composer.is_empty());
        send(&mut app, &mut ui, Button::B, Phase::Press);
        assert!(app.keyboard_open, "the first B leaves the cursor");
        send(&mut app, &mut ui, Button::B, Phase::Press);
        assert!(!app.keyboard_open && app.renaming.is_none());
        assert_eq!(app.composer, "saved draft");
    }

    #[test]
    #[cfg(feature = "live-video")]
    fn video_matte_only_clears_the_visible_picture_background() {
        let (mut app, _, mut ui) = app();
        let mut canvas = Canvas::new(1024, 768);
        let page = app.theme.pal.page;
        app.data.call_start().unwrap();
        let rgb = app.video_frame().unwrap().rgb();
        let matte = Color::rgb(rgb[0], rgb[1], rgb[2]);
        assert_ne!(page, matte);
        app.render(&mut canvas, &mut ui, 100);
        assert_eq!(canvas.get(10, 384), matte);
        assert_eq!(canvas.get(1014, 384), matte);
        for (keyboard, expected) in [(false, matte), (true, page), (false, matte)] {
            app.keyboard_open = keyboard;
            ui.sprites.begin(true, app.sprite_salt());
            app.render(&mut canvas, &mut ui, 200);
            assert_eq!(ui.sprites.clear, Some(expected));
            assert_eq!(app.theme.pal.page, page);
        }
        app.data.call_end();
        ui.sprites.begin(true, app.sprite_salt());
        app.render(&mut canvas, &mut ui, 300);
        assert_eq!(ui.sprites.clear, Some(page));
    }

    #[test]
    #[cfg(feature = "live-video")]
    fn hidden_draft_cannot_be_sent_from_video() {
        let (mut app, _, mut ui) = app();
        app.video_on_screen = true;
        app.composer = "draft".into();
        for button in [Button::A, Button::Start] {
            app.handle(
                InputEvent {
                    button,
                    phase: Phase::Press,
                },
                &mut ui,
            );
            assert_eq!(app.composer, "draft");
            assert!(!app.keyboard_open);
        }
    }

    #[test]
    fn menu_opens_settings_on_the_ways_out_and_closes_it_again() {
        let (mut app, _, mut ui, log) = app_and_log();
        let mut canvas = Canvas::new(1024, 768);
        app.render(&mut canvas, &mut ui, 1000);
        press(&mut app, &mut ui, &mut canvas, Button::Menu);
        assert!(app.in_settings());
        assert_eq!(app.settings_tab, screens::SettingsTab::Device);
        assert_eq!(ui.focus.current(), Some(screens::setting_id::LEAVE_KEEP));
        // Another page, closed with Menu; the next Menu is on the first page again.
        press(&mut app, &mut ui, &mut canvas, Button::R1);
        assert_ne!(app.settings_tab, screens::SettingsTab::Device);
        press(&mut app, &mut ui, &mut canvas, Button::Menu);
        assert!(!app.in_settings());
        press(&mut app, &mut ui, &mut canvas, Button::Menu);
        assert_eq!(app.settings_tab, screens::SettingsTab::Device);
        assert_eq!(ui.focus.current(), Some(screens::setting_id::LEAVE_KEEP));
        // Menu with the controls listed over Settings puts both away, and nothing is left.
        app.overlay = Overlay::Controls;
        press(&mut app, &mut ui, &mut canvas, Button::Menu);
        assert!(matches!(app.overlay, Overlay::None));
        assert!(!app.in_settings());
        assert!(!app.quit && log.borrow().is_empty(), "nothing was left yet");
    }

    /// Select with the controls listed puts them away and does not list them again, over
    /// the chat and over the chat list.
    #[test]
    fn select_on_the_controls_only_puts_them_away() {
        let (mut app, _, mut ui) = app();
        let mut canvas = Canvas::new(1024, 768);
        app.reduce_motion = true;
        app.render(&mut canvas, &mut ui, 1000);
        press(&mut app, &mut ui, &mut canvas, Button::Select);
        assert!(matches!(app.overlay, Overlay::Controls));
        press(&mut app, &mut ui, &mut canvas, Button::Select);
        assert!(matches!(app.overlay, Overlay::None));
        app.open_panel();
        press(&mut app, &mut ui, &mut canvas, Button::Select);
        assert!(matches!(app.overlay, Overlay::Controls));
        press(&mut app, &mut ui, &mut canvas, Button::Select);
        assert!(matches!(app.overlay, Overlay::Panel { .. }));
        assert!(!app.panel_closing);
    }

    /// With the controls listed over the chat list, a press puts them away and goes to the
    /// list: B closes it, X starts a new chat, and L1, which the list does not use, leaves
    /// it open.
    #[test]
    fn a_press_on_the_controls_over_the_chat_list_reaches_the_list() {
        for (button, closing, then) in [
            (Button::B, true, None),
            (Button::X, true, Some(PanelItem::NewChat)),
            (Button::L1, false, None),
        ] {
            let (mut app, _, mut ui) = app();
            let mut canvas = Canvas::new(1024, 768);
            app.render(&mut canvas, &mut ui, 1000);
            app.open_panel();
            press(&mut app, &mut ui, &mut canvas, Button::Select);
            press(&mut app, &mut ui, &mut canvas, button);
            assert!(matches!(app.overlay, Overlay::Panel { .. }), "{button:?}");
            assert_eq!(app.panel_closing, closing, "{button:?}");
            assert_eq!(app.panel_then, then, "{button:?}");
        }
    }

    #[test]
    fn the_first_row_leaves_with_the_agent_still_connected() {
        let (mut app, stopped, mut ui, log) = app_and_log();
        let mut canvas = Canvas::new(1024, 768);
        app.render(&mut canvas, &mut ui, 1000);
        press(&mut app, &mut ui, &mut canvas, Button::Menu);
        press(&mut app, &mut ui, &mut canvas, Button::A);
        assert!(app.quit);
        // No call and no note is left open, and the daemon is left running.
        assert_eq!(*log.borrow(), vec!["call", "note"]);
        assert_eq!(
            *stopped.borrow(),
            vec![true],
            "a note is discarded, not sent"
        );
    }

    #[test]
    fn the_second_row_leaves_and_disconnects() {
        let (mut app, _, mut ui, log) = app_and_log();
        let mut canvas = Canvas::new(1024, 768);
        app.render(&mut canvas, &mut ui, 1000);
        press(&mut app, &mut ui, &mut canvas, Button::Menu);
        press(&mut app, &mut ui, &mut canvas, Button::Down);
        assert_eq!(ui.focus.current(), Some(screens::setting_id::LEAVE_STOP));
        // Left and right change settings; on a way out they do nothing.
        press(&mut app, &mut ui, &mut canvas, Button::Right);
        assert!(!app.quit && log.borrow().is_empty());
        press(&mut app, &mut ui, &mut canvas, Button::A);
        assert!(app.quit);
        assert_eq!(*log.borrow(), vec!["call", "note", "daemon"]);
    }

    /// Y while a Hermes replies: "Stop" is the first row and tells it to stop; the commands
    /// follow, each still sending its own text.
    #[test]
    fn stop_is_first_in_the_list_while_a_hermes_replies() {
        let (told, sent) = (Rc::new(RefCell::new(0)), Rc::new(RefCell::new(Vec::new())));
        let mut app = App::with_provider(
            Theme::new(Mode::Light, 2.0),
            Box::new(Probe {
                mock: MockProvider::new(),
                stopped: Default::default(),
                replying: Some(told.clone()),
                sent: sent.clone(),
                log: Default::default(),
                ends: Default::default(),
                cards: Default::default(),
                seen: Default::default(),
            }),
        );
        app.force_screen("chat");
        let mut ui = Ui::new().unwrap();
        let mut press = |app: &mut App, button| {
            app.handle(
                InputEvent {
                    button,
                    phase: Phase::Press,
                },
                &mut ui,
            )
        };
        press(&mut app, Button::Y);
        assert!(matches!(app.overlay, Overlay::Commands));
        assert!(app.sheet.stop && app.sheet.focus == 0);
        press(&mut app, Button::A);
        assert_eq!((*told.borrow(), sent.borrow().len()), (1, 0));
        assert!(matches!(app.overlay, Overlay::None));
        // One row down is the first command, not the second.
        press(&mut app, Button::Y);
        press(&mut app, Button::Down);
        press(&mut app, Button::A);
        assert_eq!(*told.borrow(), 1);
        assert_eq!(*sent.borrow(), vec!["/status".to_owned()]);
        // The last row is the last command.
        press(&mut app, Button::Y);
        press(&mut app, Button::R2);
        press(&mut app, Button::R2);
        press(&mut app, Button::A);
        assert_eq!(sent.borrow().last().map(String::as_str), Some("/new"));
    }

    /// A note on its way when the daemon went: the mascot stops waiting, and nothing is
    /// claimed about the note. One that failed is said to have failed.
    #[test]
    fn a_note_whose_end_is_not_known_stops_the_waiting_without_a_word() {
        use crate::data::NoteEnd;
        use goblin_ui_kit::MascotState;
        for (end, said) in [(NoteEnd::Unknown, false), (NoteEnd::Failed, true)] {
            let ends = Rc::new(RefCell::new(vec![end]));
            let mut app = App::with_provider(
                Theme::new(Mode::Light, 2.0),
                Box::new(Probe {
                    mock: MockProvider::new(),
                    stopped: Default::default(),
                    ends: ends.clone(),
                    log: Default::default(),
                    replying: None,
                    sent: Default::default(),
                    cards: Default::default(),
                    seen: Default::default(),
                }),
            );
            app.force_screen("chat");
            let mut ui = Ui::new().unwrap();
            ui.mascot.set_state(MascotState::Thinking);
            app.tick(&mut ui, 1000);
            assert!(ends.borrow().is_empty());
            assert_eq!(ui.mascot.state(), MascotState::Idle, "{end:?}");
            assert_eq!(app.toast.is_some(), said, "{end:?}");
        }
    }

    /// What is typed or said in the chat answers the card the owner saw before the keyboard
    /// or the recorder covered it, not one that took its place meanwhile.
    #[test]
    fn words_and_notes_name_the_card_seen_before_it_was_covered() {
        let (cards, seen) = (Rc::default(), Rc::default());
        let mut app = App::with_provider(
            Theme::new(Mode::Light, 2.0),
            Box::new(Probe {
                mock: MockProvider::new(),
                stopped: Default::default(),
                replying: None,
                sent: Default::default(),
                ends: Default::default(),
                log: Default::default(),
                cards: Rc::clone(&cards),
                seen: Rc::clone(&seen),
            }),
        );
        app.force_screen("chat");
        let (mut ui, mut canvas) = (Ui::new().unwrap(), Canvas::new(1024, 768));
        let ask = |id: &str| {
            *cards.borrow_mut() = vec![goblin_ipc::types::RequestView {
                id: id.into(),
                heading: "Which one?".into(),
                body: String::new(),
                facts: String::new(),
                chat: MAIN_CHAT.into(),
                kind: goblin_ipc::types::RequestKind::Question,
                cut: false,
                answers: Vec::new(),
            }];
        };
        ask("prompt:p1:a");
        app.render(&mut canvas, &mut ui, 1000);
        press(&mut app, &mut ui, &mut canvas, Button::X);
        assert!(app.keyboard_open);
        // Another question takes its place under the keyboard.
        ask("prompt:p2:b");
        app.render(&mut canvas, &mut ui, 1000);
        app.composer = "The blue one".into();
        app.send_composer(&mut ui);
        // The keyboard gone, the second is seen; a third comes before the recorder opens.
        app.keyboard_open = false;
        app.render(&mut canvas, &mut ui, 1000);
        ask("prompt:p3:c");
        press(&mut app, &mut ui, &mut canvas, Button::R1);
        app.handle(
            InputEvent {
                button: Button::R1,
                phase: Phase::Release { was_hold: true },
            },
            &mut ui,
        );
        // Begun away from the chat, a note names no card.
        press(&mut app, &mut ui, &mut canvas, Button::Menu);
        assert!(app.in_settings());
        press(&mut app, &mut ui, &mut canvas, Button::F1);
        assert_eq!(
            *seen.borrow(),
            [
                Some("prompt:p1:a".to_owned()),
                Some("prompt:p2:b".to_owned()),
                None
            ]
        );
    }

    #[test]
    fn a_hold_released_before_its_hold_event_still_sends_the_note() {
        let (mut app, stopped, mut ui) = app();
        app.handle(
            InputEvent {
                button: Button::R1,
                phase: Phase::Press,
            },
            &mut ui,
        );
        app.handle(
            InputEvent {
                button: Button::R1,
                phase: Phase::Release { was_hold: true },
            },
            &mut ui,
        );
        assert_eq!(*stopped.borrow(), vec![false]);
    }

    #[test]
    fn another_talk_buttons_release_does_not_send_the_note() {
        for (owner, other) in [(Button::F1, Button::R1), (Button::R1, Button::F1)] {
            let (mut app, stopped, mut ui) = app();
            for (button, phase) in [
                (owner, Phase::Press),
                (owner, Phase::Hold),
                (other, Phase::Press),
                (other, Phase::Release { was_hold: false }),
            ] {
                app.handle(InputEvent { button, phase }, &mut ui);
            }
            assert!(stopped.borrow().is_empty());
            assert_eq!(app.talk_button, Some(owner));
            app.handle(
                InputEvent {
                    button: owner,
                    phase: Phase::Release { was_hold: true },
                },
                &mut ui,
            );
            assert_eq!(*stopped.borrow(), vec![false]);
            assert_eq!(app.talk_button, None);
        }
    }

    #[test]
    fn release_stops_a_note_even_when_an_overlay_opened() {
        let (mut app, stopped, mut ui) = app();
        app.handle(
            InputEvent {
                button: Button::R1,
                phase: Phase::Press,
            },
            &mut ui,
        );
        app.handle(
            InputEvent {
                button: Button::Menu,
                phase: Phase::Press,
            },
            &mut ui,
        );
        app.handle(
            InputEvent {
                button: Button::R1,
                phase: Phase::Release { was_hold: false },
            },
            &mut ui,
        );
        assert_eq!(*stopped.borrow(), vec![true]);
    }
}

#[cfg(test)]
mod profile_overlay_tests {
    use super::*;

    #[test]
    fn moving_profile_focus_stays_under_the_toast() {
        for mode in [Mode::Light, Mode::Dark] {
            let mut app = App::new(Theme::new(mode, 2.0));
            let mut ui = Ui::new().unwrap();
            let mut actual = Canvas::new(1024, 768);
            app.force_screen("profiles");
            app.render(&mut actual, &mut ui, 1000);
            let mut expected = Canvas::new(1024, 768);
            let mut reference_ui = Ui::new().unwrap();
            let mut p = Painter::new(&mut expected, &mut reference_ui, &app.theme, 2000);
            let rect = p.toast(
                Rect::new(0.0, 0.0, 1024.0, 768.0),
                &Toast {
                    kind: ToastKind::Info,
                    title: "Switching profile",
                    body: "work",
                },
            );
            // A ring mid-glide crosses the banner even if its target row does not.
            ui.ring.target = Some((rect.centered(rect.w * 0.6, rect.h * 0.5), 10.0));
            ui.ring.advance(1000, true);
            app.show_toast(ToastKind::Info, "Switching profile", "work");
            app.render(&mut actual, &mut ui, 2000);
            let inset = app.theme.metrics.radius_card.ceil() as i32 + 2;
            for y in (rect.y as i32 + inset)..(rect.bottom() as i32 - inset) {
                for x in (rect.x as i32 + inset)..(rect.right() as i32 - inset) {
                    assert_eq!(
                        actual.get(x, y),
                        expected.get(x, y),
                        "toast obscured at {x},{y}"
                    );
                }
            }
        }
    }

    /// A chat with a Hermes after `scenarios`, its command sheet open with Y.
    fn command_sheet(scenarios: &[&str]) -> (App, Ui) {
        let mut app = App::new(Theme::new(Mode::Light, 2.0));
        app.data.set_demo_scenario("hermes");
        for scenario in scenarios {
            app.data.set_demo_scenario(scenario);
        }
        app.force_screen("chat");
        let mut ui = Ui::new().unwrap();
        hit(&mut app, &mut ui, Button::Y);
        assert!(matches!(app.overlay, Overlay::Commands));
        (app, ui)
    }

    fn hit(app: &mut App, ui: &mut Ui, button: Button) {
        let ev = InputEvent {
            button,
            phase: Phase::Press,
        };
        app.handle(ev, ui);
    }

    /// The sheet's rows as shown: a heading after `#`.
    fn shown(app: &App) -> Vec<String> {
        let (rows, _) = app.command_rows();
        rows.iter()
            .map(|row| match row {
                commands::Row::Stop => "Stop".to_owned(),
                commands::Row::Heading(h) => format!("# {h}"),
                commands::Row::Command(c) => c.label.clone(),
            })
            .collect()
    }

    /// Moves the sheet's choice down to `label`.
    fn choose(app: &mut App, ui: &mut Ui, label: &str) {
        for _ in 0..60 {
            if shown(app).get(app.sheet.focus).map(String::as_str) == Some(label) {
                return;
            }
            hit(app, ui, Button::Down);
        }
        panic!("{label} is not in {:?}", shown(app));
    }

    /// What the owner has sent that is a command.
    fn commands_sent(app: &App) -> Vec<String> {
        let turns = app.data.main_chat().iter().filter(|t| t.from_user);
        turns
            .filter(|t| t.body.starts_with('/'))
            .map(|t| t.body.clone())
            .collect()
    }

    /// The sheet opens on what is pinned, our few until that is changed. L1 and R1 step to
    /// Hermes's commands, under its own headings in its order, and to the skills.
    #[test]
    fn the_sheet_is_what_is_pinned_then_the_commands_and_the_skills() {
        let (mut app, mut ui) = command_sheet(&["hermes-commands"]);
        assert_eq!(
            shown(&app),
            [
                "/status",
                "/model",
                "/help",
                "/retry",
                "/undo",
                "/compress",
                "/new"
            ]
        );
        assert_eq!(app.sheet.focus, 0);
        hit(&mut app, &mut ui, Button::L1);
        assert_eq!(app.sheet.tab, commands::Tab::Pinned, "nothing before it");
        hit(&mut app, &mut ui, Button::R1);
        let rows = shown(&app);
        let headings: Vec<&str> = rows.iter().filter_map(|r| r.strip_prefix("# ")).collect();
        assert_eq!(
            headings,
            ["Session", "Configuration", "Tools & Skills", "Info"]
        );
        assert_eq!(rows[1..3], ["/new", "/retry"], "Hermes's order");
        assert_eq!(rows.iter().filter(|r| *r == "/status").count(), 1);
        assert_eq!(app.sheet.focus, 1, "the first command, not its heading");
        hit(&mut app, &mut ui, Button::R1);
        assert_eq!(shown(&app), ["/pdf", "/weather"]);
        hit(&mut app, &mut ui, Button::Down);
        hit(&mut app, &mut ui, Button::R1);
        assert_eq!(app.sheet.tab, commands::Tab::Skills, "nothing after it");
        hit(&mut app, &mut ui, Button::L1);
        assert_eq!(shown(&app)[0], "# Session");
        hit(&mut app, &mut ui, Button::R1);
        hit(&mut app, &mut ui, Button::A);
        assert_eq!(commands_sent(&app), ["/pdf"]);
        assert!(matches!(app.overlay, Overlay::None));
    }

    /// What Y does in the sheet, as its hints say it.
    fn y_does(app: &App) -> Option<&'static str> {
        let hints = app.command_hints();
        let y = hints.items().iter().find(|h| h.button == Button::Y);
        y.map(|h| h.label)
    }

    /// Y pins the command or skill chosen, last, and unpins one that is: there in place, so
    /// that Y again takes it back. It never closes the sheet. With nothing pinned our few do
    /// not come back, and Y then A sends nothing.
    #[test]
    fn y_pins_and_unpins() {
        let (mut app, mut ui) = command_sheet(&["hermes-commands"]);
        let first = shown(&app);
        assert_eq!(y_does(&app), Some("Unpin"));
        hit(&mut app, &mut ui, Button::Y);
        assert!(matches!(app.overlay, Overlay::Commands));
        assert_eq!(app.pins()[0], "model");
        assert_eq!((shown(&app), app.sheet.focus), (first, 0));
        assert_eq!(y_does(&app), Some("Pin"));
        hit(&mut app, &mut ui, Button::Y);
        assert_eq!(app.pins()[0], "status", "back in its place");
        hit(&mut app, &mut ui, Button::Y);

        hit(&mut app, &mut ui, Button::R1);
        choose(&mut app, &mut ui, "/bg");
        assert_eq!(y_does(&app), Some("Pin"));
        hit(&mut app, &mut ui, Button::Y);
        hit(&mut app, &mut ui, Button::R1);
        hit(&mut app, &mut ui, Button::Y);
        hit(&mut app, &mut ui, Button::B);
        assert!(matches!(app.overlay, Overlay::None));
        hit(&mut app, &mut ui, Button::Y);
        let pinned = [
            "/model",
            "/help",
            "/retry",
            "/undo",
            "/compress",
            "/new",
            "/bg",
            "/pdf",
        ];
        assert_eq!(shown(&app), pinned);

        for _ in pinned {
            assert_eq!(y_does(&app), Some("Unpin"));
            hit(&mut app, &mut ui, Button::Y);
            hit(&mut app, &mut ui, Button::Down);
        }
        assert!(app.pins().is_empty());
        hit(&mut app, &mut ui, Button::B);
        hit(&mut app, &mut ui, Button::Y);
        assert!(shown(&app).is_empty());
        assert_eq!(y_does(&app), None);
        hit(&mut app, &mut ui, Button::A);
        assert!(commands_sent(&app).is_empty());
    }

    /// Before the profile's settings are read, Y changes nothing: it would be our few that
    /// were changed, and what the profile had pinned lost.
    #[test]
    fn nothing_is_pinned_before_the_settings_are_known() {
        let (mut app, mut ui) = command_sheet(&["hermes-commands"]);
        app.data.set_demo_scenario("pins-unknown");
        hit(&mut app, &mut ui, Button::Y);
        assert_eq!(app.data.setting(crate::data::PINNED), None);

        // Known while the sheet is open: it shows them and no others, in their order, and a
        // change starts from them.
        app.tick(&mut ui, 1000);
        let set = |app: &mut App, pins: serde_json::Value| {
            app.data.set_setting(crate::data::PINNED, pins).unwrap();
        };
        set(&mut app, serde_json::json!(["new", "status"]));
        app.tick(&mut ui, 1016);
        assert_eq!(shown(&app), ["/new", "/status"]);
        hit(&mut app, &mut ui, Button::Y);
        hit(&mut app, &mut ui, Button::Y);
        assert_eq!(app.pins(), ["new", "status"]);

        let (mut app, mut ui) = command_sheet(&["hermes-commands", "pins-unknown"]);
        set(&mut app, serde_json::json!([]));
        app.tick(&mut ui, 1000);
        assert!(shown(&app).is_empty());
    }

    /// X finds a command by part of its name or a word of what it does, in the commands or
    /// the skills: from the pinned ones, in the commands. B clears what was found, and then
    /// closes.
    #[test]
    fn x_finds_commands_by_name_and_description_and_b_clears() {
        let (mut app, mut ui) = command_sheet(&["hermes-commands"]);
        hit(&mut app, &mut ui, Button::X);
        assert!(app.sheet.typing);
        assert_eq!(app.sheet.tab, commands::Tab::Commands);
        // A types the key under the focus, X takes it back, as in the composer.
        hit(&mut app, &mut ui, Button::A);
        assert_eq!(app.sheet.filter.chars().count(), 1);
        hit(&mut app, &mut ui, Button::X);
        assert_eq!(app.sheet.filter, "");
        app.sheet.filter = "COMP".into();
        hit(&mut app, &mut ui, Button::Start);
        assert!(!app.sheet.typing);
        assert_eq!(shown(&app), ["# Session", "/compress", "/context"]);
        app.sheet.filter = "token".into();
        assert_eq!(shown(&app), ["# Session", "/status", "# Info", "/usage"]);
        app.sheet.filter = "pdf".into();
        assert!(shown(&app).is_empty());
        hit(&mut app, &mut ui, Button::R1);
        assert_eq!(shown(&app), ["/pdf"]);
        hit(&mut app, &mut ui, Button::B);
        assert_eq!(app.sheet.filter, "");
        assert!(matches!(app.overlay, Overlay::Commands));
        hit(&mut app, &mut ui, Button::B);
        assert!(matches!(app.overlay, Overlay::None));
    }

    /// A command that does nothing without words after it opens the keyboard with it typed;
    /// Start does so for any command. Nothing goes out bare, and a draft is kept after it.
    #[test]
    fn a_command_that_needs_words_never_goes_out_bare() {
        let (mut app, mut ui) = command_sheet(&["hermes-commands"]);
        hit(&mut app, &mut ui, Button::R1);
        choose(&mut app, &mut ui, "/bg");
        hit(&mut app, &mut ui, Button::A);
        assert!(commands_sent(&app).is_empty());
        assert!(app.keyboard_open && matches!(app.overlay, Overlay::None));
        assert_eq!(app.composer, "/bg ");

        let (mut app, mut ui) = command_sheet(&["hermes-commands"]);
        app.composer = "the long way".into();
        hit(&mut app, &mut ui, Button::Start);
        assert_eq!(app.composer, "/status the long way");
        assert!(app.keyboard_open && commands_sent(&app).is_empty());
    }

    /// While a reply is under way, Stop comes first, and every command is sent as it is
    /// when nothing is: Hermes decides what to do with it, as with one typed.
    #[test]
    fn while_hermes_replies_every_command_is_sent() {
        let (mut app, mut ui) = command_sheet(&["hermes-commands", "replying"]);
        assert_eq!(shown(&app)[..2], ["Stop", "/status"]);
        // There is nothing to pin in Stop, and Y leaves the sheet open.
        assert_eq!(y_does(&app), None);
        hit(&mut app, &mut ui, Button::Y);
        assert!(matches!(app.overlay, Overlay::Commands));
        // On Stop: no words to add, and B is there whatever else fits.
        let hints: Vec<(Button, &str)> = app
            .command_hints()
            .items()
            .iter()
            .map(|h| (h.button, h.label))
            .collect();
        assert_eq!(hints[..2], [(Button::A, "Stop"), (Button::B, "Close")]);
        assert!(!hints.iter().any(|(b, _)| *b == Button::Start));
        choose(&mut app, &mut ui, "/model");
        hit(&mut app, &mut ui, Button::A);
        assert_eq!(commands_sent(&app), ["/model"]);
        assert!(app.toast.is_none() && app.data.can_stop_reply());
    }

    /// Before Hermes has said what it offers, or with a plugin that never does, the sheet is
    /// our own few, as it always was: A sends, and nothing else is offered.
    #[test]
    fn before_hermes_says_its_commands_the_sheet_is_our_own_few() {
        let (mut app, mut ui) = command_sheet(&[]);
        let labels: Vec<&str> = commands::COMMON.iter().map(|c| c.0).collect();
        assert_eq!(shown(&app), labels);
        for button in [Button::R1, Button::X, Button::Start] {
            hit(&mut app, &mut ui, button);
            assert!(matches!(app.overlay, Overlay::Commands), "{button:?}");
            let sheet = &app.sheet;
            assert!(
                sheet.tab == commands::Tab::Pinned && !sheet.typing && !app.keyboard_open,
                "{button:?}"
            );
        }
        hit(&mut app, &mut ui, Button::Down);
        hit(&mut app, &mut ui, Button::A);
        assert_eq!(commands_sent(&app), ["/model"]);
        assert_eq!(app.command_hints().items().len(), 2, "A and B, as always");
    }

    /// Select lists the sheet's own buttons; a press there goes back to the sheet and does
    /// what was listed.
    #[test]
    fn the_controls_over_the_command_sheet_list_its_buttons() {
        let (mut app, mut ui) = command_sheet(&["hermes-commands"]);
        hit(&mut app, &mut ui, Button::Select);
        assert!(matches!(app.overlay, Overlay::Controls));
        let listed: Vec<Button> = app.controls.iter().map(|(b, _)| *b).collect();
        for button in [
            Button::A,
            Button::X,
            Button::Y,
            Button::Start,
            Button::R1,
            Button::B,
        ] {
            assert!(listed.contains(&button), "{button:?} in {listed:?}");
        }
        hit(&mut app, &mut ui, Button::Down);
        assert!(matches!(app.overlay, Overlay::Commands));
        assert_eq!(shown(&app)[app.sheet.focus], "/model");
        hit(&mut app, &mut ui, Button::Select);
        hit(&mut app, &mut ui, Button::Select);
        assert!(matches!(app.overlay, Overlay::Commands));
    }
}
