//! The data the UI renders, behind a [`DataProvider`] trait: the live client (`live.rs`) on a
//! handheld, the mock here for a window on a PC and for tests. The mock implements navigable Chat (with a simulated streaming reply), side
//! chats, notifications and device status.

use std::collections::HashMap;

pub use goblin_ipc::types::Consent;
use goblin_ui_kit::widgets::{LinkState, TurnStatus};

/// Where a call is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallPhase {
    /// Starting.
    Connecting,
    /// The microphone is open.
    Listening,
    /// Muse is working on what was said.
    Thinking,
    /// Muse is speaking.
    Speaking,
}

/// A call in progress.
#[derive(Clone, Debug, PartialEq)]
pub struct CallView {
    /// Phase.
    pub phase: CallPhase,
    /// The microphone is muted.
    pub muted: bool,
}

/// Pills shown by the mock provider (the live app shows Muse's suggestions instead).
pub const DEFAULT_QUICK_REPLIES: [&str; 5] = ["Yes", "No", "Continue", "Tell me more", "Stop"];

/// The id of the main chat.
pub const MAIN_CHAT: &str = "main";

/// The setting that holds what the owner pinned in a Hermes's command sheet: names, or null
/// until they change it.
pub const PINNED: &str = "hermes.pinned";

/// How many of an agent's latest steps are kept to show while it works.
pub const MAX_STEPS: usize = 3;

/// The latest steps an agent has said it is on, oldest first, at most [`MAX_STEPS`].
#[derive(Clone, Debug, Default)]
pub struct Steps {
    list: Vec<String>,
    /// The newest came with a streaming cursor after it: it is still being written.
    streaming: bool,
}

impl Steps {
    /// The steps, oldest first.
    pub fn list(&self) -> &[String] {
        &self.list
    }

    /// Forgets them all.
    pub fn clear(&mut self) {
        self.list.clear();
        self.streaming = false;
    }

    /// Keeps `text`, the step the agent says it is on, as the newest. The text comes from the
    /// agent: it is put on one line and cut to 200 characters. Nothing new is said by an
    /// empty one (an agent says that much only to show it is still working), by one that is
    /// only a code fence or a repeat count, or by the same step again. The newest is replaced
    /// by itself with a repeat count that has grown ("… (×2)"), and, while it is being
    /// streamed in behind a cursor ("… ▉", which is not kept), by any line that goes on from
    /// it. Otherwise a step that merely begins as the newest does ("ls", then "ls -la") is a
    /// step of its own.
    pub fn push(&mut self, text: &str) {
        let mut line = String::new();
        for word in text.split(|c: char| c.is_whitespace() || c.is_control()) {
            if !word.is_empty() {
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
        }
        let line = line.trim_matches('`').trim();
        let cursor = line.strip_suffix('\u{2589}');
        let line: String = cursor.unwrap_or(line).trim().chars().take(200).collect();
        // A repeat count at the end, as Hermes writes it: " (×N)".
        let counted = |s: &str| -> String {
            s.strip_suffix(')')
                .and_then(|s| s.rsplit_once("(\u{d7}"))
                .filter(|(_, n)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
                .map_or(s, |(base, _)| base)
                .trim_end()
                .to_owned()
        };
        let base = counted(&line);
        if base.is_empty() {
            return;
        }
        let streaming = std::mem::replace(&mut self.streaming, cursor.is_some());
        match self.list.last_mut() {
            Some(newest)
                if base == counted(newest) || (streaming && base.starts_with(newest.as_str())) =>
            {
                *newest = line
            }
            _ => {
                self.list.push(line);
                if self.list.len() > MAX_STEPS {
                    self.list.remove(0);
                }
            }
        }
    }
}

/// One consent toggle (`commands.consent.set` field).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsentKind {
    /// `system.run`.
    Shell,
    /// `file.read`.
    FileRead,
    /// `file.write`.
    FileWrite,
    /// Writes beyond the profile's own folder.
    FileWriteOutsideHome,
    /// Owner drop-in commands.
    DropIns,
}

impl ConsentKind {
    /// Reads this toggle from `c`.
    pub fn get(self, c: &Consent) -> bool {
        match self {
            ConsentKind::Shell => c.shell,
            ConsentKind::FileRead => c.file_read,
            ConsentKind::FileWrite => c.file_write,
            ConsentKind::FileWriteOutsideHome => c.file_write_outside_home,
            ConsentKind::DropIns => c.drop_ins,
        }
    }
    /// Sets this toggle in `c`.
    pub fn set(self, c: &mut Consent, on: bool) {
        match self {
            ConsentKind::Shell => c.shell = on,
            ConsentKind::FileRead => c.file_read = on,
            ConsentKind::FileWrite => c.file_write = on,
            ConsentKind::FileWriteOutsideHome => c.file_write_outside_home = on,
            ConsentKind::DropIns => c.drop_ins = on,
        }
    }
}

/// The kind of agent a profile is paired with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentKind {
    /// Muse, paired over Bluetooth from the Muse app.
    Muse,
    /// A Hermes Agent the owner runs, paired with a link.
    Hermes,
}

impl AgentKind {
    /// What it is called on screen.
    pub fn label(self) -> &'static str {
        match self {
            AgentKind::Muse => "Muse",
            AgentKind::Hermes => "Hermes",
        }
    }
}

/// One profile (an agent this handheld can serve), as the app lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileEntry {
    /// Random profile reference independent of pairing.
    pub profile_ref: Option<String>,
    /// Local random reference. It follows the pairing across profile renames.
    pub pairing_ref: Option<String>,
    /// The profile's name.
    pub name: String,
    /// The one being served now.
    pub active: bool,
    /// Paired with an agent.
    pub paired: bool,
    /// Which kind, once paired.
    pub agent: Option<AgentKind>,
}

impl ProfileEntry {
    /// Only the matching provider can offer an update for this pairing.
    pub fn update_key(&self) -> Option<&str> {
        let key = self.pairing_ref.as_deref()?;
        let suffix = key.strip_prefix(match self.agent? {
            AgentKind::Muse => "muse-",
            AgentKind::Hermes => "hermes-",
        })?;
        (self.paired && suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit()))
            .then_some(key)
    }
}

/// How far a pairing has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairStep {
    /// Asked for; the radio is coming up.
    Opening,
    /// The profile needs its SDK token first: the handheld is serving a page for the
    /// owner's phone (`detail` holds its address).
    Token,
    /// A Hermes link was pasted on the page, and the handheld is connecting to that Hermes.
    Connecting,
    /// Waiting for the Muse app to find the handheld.
    Waiting,
    /// The app is connected.
    Connected,
    /// Confirmed in the app; it is choosing the network.
    Confirmed,
    /// The credentials are being checked with Muse.
    Checking,
    /// Paired.
    Done,
    /// It did not work (the text says why).
    Failed,
    /// Closed by the owner.
    Cancelled,
    /// Nobody came in time.
    TimedOut,
}

impl PairStep {
    /// Whether the pairing is over, one way or another.
    pub fn ended(self) -> bool {
        matches!(
            self,
            PairStep::Done | PairStep::Failed | PairStep::Cancelled | PairStep::TimedOut
        )
    }
}

/// A pairing under way or just ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingView {
    /// The profile being paired.
    pub profile: String,
    /// With a Hermes Agent rather than Muse.
    pub hermes: bool,
    /// The name to choose in the Muse app, once known.
    pub ble_name: String,
    /// How far it has got.
    pub step: PairStep,
    /// Why it failed.
    pub detail: String,
}

/// A single chat turn.
#[derive(Clone, Debug)]
pub struct Turn {
    /// True for a message the user sent.
    pub from_user: bool,
    /// Markdown body (plain for user turns).
    pub body: String,
    /// Delivery status.
    pub status: TurnStatus,
    /// Pictures and clips sent with the message.
    pub media: Vec<crate::media::Media>,
    /// When it was sent (Unix ms); 0 when unknown.
    pub at: u64,
    /// An emoji reaction on it.
    pub reaction: Option<String>,
}

impl Turn {
    /// A completed user turn.
    pub fn user(body: &str) -> Self {
        Turn {
            from_user: true,
            body: body.into(),
            status: TurnStatus::Done,
            media: Vec::new(),
            at: 0,
            reaction: None,
        }
    }

    /// A completed agent turn.
    pub fn agent(body: &str) -> Self {
        Turn {
            from_user: false,
            body: body.into(),
            status: TurnStatus::Done,
            media: Vec::new(),
            at: 0,
            reaction: None,
        }
    }
}

/// A side chat summary.
#[derive(Clone, Debug)]
pub struct SideChat {
    /// Chat id (as `chat.*` IPC calls name it).
    pub id: String,
    /// Title.
    pub title: String,
    /// Whether it has replies the owner has not seen.
    pub unread: bool,
}

/// Device status fields.
#[derive(Clone, Debug)]
pub struct DeviceStatus {
    /// Link state.
    pub link: LinkState,
    /// Last error (empty if none).
    pub last_error: String,
    /// Battery percent.
    pub battery: u8,
    /// Whether charging.
    pub charging: bool,
    /// Free storage caption.
    pub storage: String,
    /// Temperature caption.
    pub temperature: String,
}

/// How a voice note that the daemon sent by itself, at its longest, ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteEnd {
    Sent,
    Failed,
    /// The daemon went away while the note was on its way.
    Unknown,
}

/// The read-only data the UI renders.
pub trait DataProvider {
    /// The agent's display name.
    fn agent_name(&self) -> &str;
    /// The transcript of the open chat (the main chat unless a side chat is open).
    fn main_chat(&self) -> &[Turn];
    /// A confirmed recipient and connection for actions on the transcript.
    fn message_owner(&self) -> Option<(&str, AgentKind, u64)> {
        None
    }
    /// May retain an existing draft during refresh. Never authorizes an action.
    fn message_draft_owner(&self) -> Option<(&str, AgentKind, u64)> {
        self.message_owner()
    }
    /// Stable across history pages. Simulated transcripts can use their index.
    fn message_id(&self, _index: usize) -> Option<&str> {
        None
    }
    /// Whether a row is the owner's plain text, eligible for explicit resend.
    fn resendable(&self, _index: usize) -> bool {
        false
    }
    /// The id of the open chat ([`MAIN_CHAT`] or a side chat id).
    fn active_chat(&self) -> &str {
        MAIN_CHAT
    }
    /// The open side chat's title, or `None` for the main chat.
    fn active_chat_title(&self) -> Option<&str> {
        let id = self.active_chat();
        (id != MAIN_CHAT).then(|| {
            self.side_chats()
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.title.as_str())
                .unwrap_or("Side chat")
        })
    }
    /// Side chats the daemon knows about.
    fn side_chats(&self) -> &[SideChat];
    /// Whether the daemon holds notices the owner has not been shown. (A notice is what
    /// lights the handheld's LED while the app is closed; with it open they count as seen.)
    fn unseen_notices(&self) -> bool;
    /// Device status.
    fn status(&self) -> &DeviceStatus;

    // ---- actions and time ------------------------------------------------------------------

    /// Command consent toggles as the daemon enforces them.
    fn consent(&self) -> Consent;

    /// Sends a user message to the open chat. `request` is the card the owner last saw
    /// there, which the words may answer. `Err` carries a short message for a toast.
    fn send_user(&mut self, text: &str, request: Option<&str>) -> Result<(), String>;
    /// Send only after the owner presses Start for this exact recipient.
    fn send_update(&mut self, text: &str, key: &str, epoch: u64) -> Result<(), String> {
        if self.update_target() != Some((key, epoch)) {
            return Err("Profile changed".into());
        }
        self.send_user(text, None)
    }
    /// Opens a chat by id ([`MAIN_CHAT`] or a side chat id).
    fn open_chat(&mut self, id: &str);
    /// Starts a new side chat and opens it. Muse creates it with its first message.
    fn new_side_chat(&mut self) -> Result<(), String>;
    /// Gives a side chat a new title on this device.
    fn rename_side_chat(&mut self, _id: &str, _title: &str) -> Result<(), String> {
        Err("Not available".into())
    }
    /// Forgets a side chat on this device (Muse keeps the conversation).
    fn forget_side_chat(&mut self, _id: &str) -> Result<(), String> {
        Ok(())
    }
    /// Turns one consent toggle on or off.
    fn set_consent(&mut self, kind: ConsentKind, on: bool) -> Result<(), String>;
    /// Tells the daemon every notice has been seen.
    fn mark_notices_seen(&mut self);
    /// A device setting as the daemon holds it (`settings.get` key), if known.
    fn setting(&self, _key: &str) -> Option<serde_json::Value> {
        None
    }
    /// Changes a device setting; the daemon saves it.
    fn set_setting(&mut self, _key: &str, _value: serde_json::Value) -> Result<(), String> {
        Ok(())
    }
    /// Changes whenever any setting does (so the app re-applies them).
    fn settings_rev(&self) -> u64 {
        0
    }
    /// Why a change to a setting was not kept, once.
    fn take_setting_error(&mut self) -> Option<String> {
        None
    }
    /// Whether replies to voice notes are spoken (voice-to-voice); off means speech-to-text.
    fn voice_to_voice(&self) -> bool {
        false
    }
    /// Turns voice-to-voice on or off.
    fn set_voice_to_voice(&mut self, _on: bool) -> Result<(), String> {
        Ok(())
    }
    /// The profiles on this handheld; empty when they cannot be listed.
    fn profiles(&self) -> Vec<ProfileEntry> {
        Vec::new()
    }
    /// A single active profile, after the daemon has confirmed the selection.
    fn update_profile(&self) -> Option<&ProfileEntry> {
        None
    }
    /// Confirmed pairing and connection generation for an update draft.
    /// A provider that cannot confirm the recipient must decline.
    fn update_target(&self) -> Option<(&str, u64)> {
        None
    }
    /// The kind of agent the profile in use is paired with.
    fn agent_kind(&self) -> Option<AgentKind> {
        self.profiles().into_iter().find(|p| p.active)?.agent
    }
    /// Serves another profile. Everything shown belongs to the profile served, so the
    /// conversation on screen is dropped at once.
    fn switch_profile(&mut self, _name: &str) -> Result<(), String> {
        Err("Not available".into())
    }
    /// Creates an empty profile and returns its name.
    fn create_profile(&mut self) -> Result<String, String> {
        Err("Not available".into())
    }
    /// Gives a profile another name. Its pairing, chats, files and access stay with it.
    fn rename_profile(&mut self, _name: &str, _new_name: &str) -> Result<(), String> {
        Err("Not available".into())
    }
    /// Deletes a profile's credentials and cached conversations.
    fn delete_profile(&mut self, _name: &str) -> Result<(), String> {
        Err("Not available".into())
    }
    /// Forgets a profile's pairing on this handheld.
    fn unpair_profile(&mut self, _name: &str) -> Result<(), String> {
        Err("Not available".into())
    }
    /// Opens pairing for a profile: with Muse over Bluetooth, or (`hermes`) with a Hermes
    /// Agent through a link pasted into a page the handheld serves.
    fn pair_start(&mut self, _name: &str, _hermes: bool) -> Result<(), String> {
        Err("Not available".into())
    }
    /// Closes an open pairing.
    fn pair_cancel(&mut self) {}
    /// The pairing under way, or the one that just ended.
    fn pairing(&self) -> Option<PairingView> {
        None
    }
    /// Forgets a pairing that has ended (its result has been shown).
    fn pairing_seen(&mut self) {}
    /// How far the file commands may reach for the profile served.
    fn set_file_scope(&mut self, _scope: goblin_ipc::types::FileScope) -> Result<(), String> {
        Err("Not available".into())
    }
    /// Stops the daemon, so nothing stays connected once the app has closed.
    fn shutdown_daemon(&mut self) {}
    /// What Muse has asked the owner and is waiting on, oldest first.
    fn requests(&self) -> Vec<goblin_ipc::types::RequestView> {
        Vec::new()
    }
    /// The owner's answer to a request (`no`, `yes` or `hour`).
    fn request_decide(&mut self, _id: &str, _answer: &str) -> Result<(), String> {
        Err("Not available".into())
    }
    /// What the profile's Muse has built and installed here, those waiting first.
    fn builds(&self) -> Vec<goblin_ipc::types::BuildItem> {
        Vec::new()
    }
    /// Whether Muse may install what it builds.
    fn set_build_access(&mut self, _access: goblin_ipc::types::BuildAccess) -> Result<(), String> {
        Err("Not available".into())
    }
    /// The owner's answer to an install that is waiting.
    fn build_decide(
        &mut self,
        _name: &str,
        _request: Option<&str>,
        _approve: bool,
    ) -> Result<(), String> {
        Err("Not available".into())
    }
    /// Removes something Muse installed.
    fn build_remove(&mut self, _name: &str) -> Result<(), String> {
        Err("Not available".into())
    }
    /// Whether the daemon starts when the handheld does; `None` where the device has no way
    /// to arrange that (the Settings row is then left out).
    fn autostart(&self) -> Option<bool> {
        None
    }
    /// Turns start with the handheld on or off.
    fn set_autostart(&mut self, _on: bool) -> Result<(), String> {
        Err("Not available".into())
    }
    /// Asks for messages older than those shown in the open chat, if there may be any and
    /// none are on their way. Returns whether a request was started.
    fn load_older(&mut self) -> bool {
        false
    }
    /// How many older messages were put in front of the open chat since the last call.
    fn take_older_added(&mut self) -> usize {
        0
    }
    /// The quick-reply pills for the open chat (Muse's suggestions in the live app).
    fn quick_replies(&self) -> Vec<String> {
        DEFAULT_QUICK_REPLIES
            .iter()
            .map(|s| s.to_string())
            .collect()
    }
    /// The call in progress, if any.
    fn call(&self) -> Option<CallView> {
        None
    }

    #[cfg(feature = "live-video")]
    fn video_frame(&self) -> Option<std::sync::Arc<crate::live_video::Frame>> {
        None
    }
    #[cfg(feature = "live-video")]
    fn video_unavailable(&self) -> bool {
        false
    }
    #[cfg(feature = "live-video")]
    fn video_active(&self) -> bool {
        false
    }
    #[cfg(feature = "live-video")]
    fn video_failed(&mut self) {}
    /// Why the last call ended (taken once).
    fn take_call_end(&mut self) -> Option<String> {
        None
    }
    /// Starts a call (in the open chat).
    fn call_start(&mut self) -> Result<(), String> {
        Err("Not available".into())
    }
    /// Hangs up.
    fn call_end(&mut self) {}
    /// Interrupts Muse's reply.
    fn call_barge_in(&mut self) {}
    /// Mutes or unmutes the microphone.
    fn call_mute(&mut self, _muted: bool) {}
    /// Where the agent's own avatar files are, once the daemon has prepared them.
    fn avatar_dir(&self) -> Option<String> {
        None
    }
    /// The longest a voice note may be, in seconds (the daemon says when recording starts).
    fn note_cap_s(&self) -> u32 {
        60
    }
    /// The microphone's level while recording (0..1), when the provider measures it.
    fn mic_level(&self) -> Option<f32> {
        None
    }
    /// Whether a reply is being spoken.
    fn speaking(&self) -> bool {
        false
    }
    /// Stops the reply being spoken.
    fn stop_speaking(&mut self) {}
    /// Whether a reply is under way in the open chat that its agent can be told to stop.
    fn can_stop_reply(&self) -> bool {
        false
    }
    /// The slash commands the Hermes this profile is paired with said it offers, as the
    /// daemon checked and kept them: empty before it has said, and with an older plugin.
    fn hermes_commands(&self) -> &[goblin_ipc::types::HermesCommand] {
        &[]
    }
    /// Asks the agent to stop the reply under way in the open chat.
    fn stop_reply(&mut self) -> Result<(), String> {
        Err("Not available".into())
    }
    /// Takes notice that a reply in the open chat was stopped.
    fn take_reply_stopped(&mut self) -> bool {
        false
    }
    /// Takes notice that a reply in the open chat failed: why, in the agent's words, or "".
    fn take_reply_failed(&mut self) -> Option<String> {
        None
    }
    /// Start an unsent voice attachment. Never fall back to a voice note.
    fn start_attachment(&mut self) -> Result<(), String> {
        Err("Voice attachment unavailable".into())
    }
    /// Take the local handle for a finished recording, without copying audio.
    fn take_attachment(&mut self) -> Option<Result<String, ()>> {
        None
    }
    /// Forget the unsent recording without touching the text.
    fn discard_attachment(&mut self, _note: String) {}
    /// Explicitly send a voice attachment together with the current draft.
    fn send_attachment(&mut self, _note: &str, _text: &str) -> Result<(), String> {
        Err("Voice attachment unavailable".into())
    }
    /// Starts recording a voice note for the open chat (push-to-talk pressed). `request` is
    /// the card the owner last saw there, which the note may answer.
    fn ptt_start(&mut self, _request: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    /// Ends the recording: sends it, or discards it with `cancel`.
    fn ptt_stop(&mut self, _cancel: bool) -> Result<(), String> {
        Ok(())
    }
    /// Takes notice that the note reached its longest and was sent as it was.
    fn take_note_sent(&mut self) -> bool {
        false
    }
    /// How the note that was sent at its longest ended, once known.
    fn take_self_sent_result(&mut self) -> Option<NoteEnd> {
        None
    }
    /// Takes notice that capture ended without a release.
    fn take_note_end(&mut self) -> bool {
        false
    }
    /// Advances provider state (mock streaming, live IPC traffic). Call once per frame; returns
    /// true when anything visible changed.
    fn pump(&mut self, now_ms: u64) -> bool;

    /// An asynchronous profile operation was refused by the daemon.
    fn take_profile_error(&mut self) -> Option<String> {
        None
    }
    /// What Muse says it is doing right now ("Researching facts"), or empty.
    fn activity(&self) -> String {
        String::new()
    }
    /// The latest steps of the turn the agent is working on in the open chat, oldest first
    /// (see [`Steps::push`]): empty when it is not working there or has named none yet.
    fn steps(&self) -> &[String] {
        &[]
    }
    /// Whether Muse is working on or replying to a turn (drives the mascot).
    fn agent_busy(&self) -> bool;
    /// Whether the provider needs frames at display rate (e.g. text streaming in).
    fn animating(&self) -> bool {
        false
    }
    /// Demo/screenshot scenario ("markdown", "empty", "offline", "long", "working"). Live
    /// providers ignore it.
    fn set_demo_scenario(&mut self, _name: &str) {}
    /// Demo/screenshot control of the reply pills. Live providers ignore it.
    fn set_demo_quick_replies(&mut self, _replies: Vec<String>) {}
    /// Demo: the answers given to requests so far, as `(request, answer)`. Live providers
    /// keep none.
    fn demo_answers(&self) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// An in-memory mock provider used by the shell and the golden tests.
pub struct MockProvider {
    /// Agent name.
    pub name: String,
    /// Main chat turns.
    pub chat: Vec<Turn>,
    /// Side chats.
    pub sides: Vec<SideChat>,
    /// Whether a notice is waiting to be seen.
    pub unseen: bool,
    /// Status.
    pub device: DeviceStatus,
    /// Consent toggles.
    pub consent: Consent,
    /// Voice-to-voice setting.
    pub voice_to_voice: bool,
    /// Start with the handheld (`None`: the device cannot).
    pub autostart: Option<bool>,
    /// The profiles, and a pairing being shown.
    pub profiles: Vec<ProfileEntry>,
    /// A pairing under way.
    pub pairing: Option<PairingView>,
    /// A reply is being spoken (tests set it).
    pub speaking: bool,
    /// Simulated call.
    pub call: Option<CallView>,
    /// Settings changed on this device (keys as the daemon names them).
    pub settings: HashMap<String, serde_json::Value>,
    settings_rev: u64,
    /// Demo: what Muse built.
    pub builds: Vec<goblin_ipc::types::BuildItem>,
    /// Demo: what Muse has asked.
    pub requests: Vec<goblin_ipc::types::RequestView>,
    /// Demo: the answers given to requests, in order.
    pub answered: Vec<(String, String)>,
    /// Demo: directory of prepared avatar files (`GOBLIN_DEMO_AVATAR`).
    pub avatar_dir: Option<String>,
    /// Demo: what Muse is doing (also makes it busy).
    pub demo_activity: String,
    /// Demo: the agent is at work, and the steps it has named so far.
    pub demo_working: bool,
    /// Demo: see [`DataProvider::steps`].
    pub demo_steps: Steps,
    /// Reply pills (defaults unless a demo sets them).
    pub quick: Vec<String>,
    /// Demo: the commands a Hermes offers.
    pub hermes_commands: Vec<goblin_ipc::types::HermesCommand>,
    /// Demo: a reply is under way that can be stopped.
    pub replying: bool,
    call_end_reason: Option<String>,
    /// The open chat id.
    active: String,
    /// Transcripts of the chats that are not open (the open one lives in `chat`).
    parked: HashMap<String, Vec<Turn>>,
    /// A simulated reply is due to start on the next pump.
    reply_pending: bool,
    /// Next reveal time of the simulated streaming reply.
    reply_next_ms: Option<u64>,
}

impl MockProvider {
    /// The waiting install described as `words` and run with `args`, in Settings and in
    /// its card alike.
    fn demo_install<'a>(&mut self, words: &str, args: impl IntoIterator<Item = &'a str>) {
        let Some(b) = self.builds.iter_mut().find(|b| b.name == "battery.check") else {
            return;
        };
        b.description = words.to_owned();
        b.run.truncate(1);
        b.run.extend(args.into_iter().map(str::to_owned));
        let (body, facts) = (b.description.clone(), b.request_facts());
        for r in self.requests.iter_mut() {
            r.body = body.clone();
            r.facts = facts.clone();
        }
    }

    /// Builds a populated mock. Content is synthetic and generic (no app text copied).
    pub fn new() -> Self {
        let chat = vec![
            Turn::user("Can you keep an eye on the handheld's battery and tell me when it dips below 20%?"),
            Turn::agent(
                "Done. I'll watch the battery and ping you here when it crosses **20%**.\n\nWhile I'm at it, here's what I can do from this device right now:\n\n- Read your main chat and side chats\n- Send text, images and voice notes\n- Run device commands you approve\n\nWant me to set up a low-battery reminder with a custom threshold?",
            ),
            Turn::user("20% is fine. Also, what's our plan for the game you were building?"),
            Turn::agent(
                "Here's where the breakout clone stands:\n\n1. Paddle and ball physics are in\n2. Brick layout loads from `levels/01.toml`\n3. Still to do: sound and a win screen\n\nI will have a new build ready in a few minutes and tell you here when it is.",
            ),
        ];
        let sides = vec![
            SideChat {
                id: "side-1".into(),
                title: "Breakout clone — build log".into(),
                unread: true,
            },
            SideChat {
                id: "side-2".into(),
                title: "Weekend trip ideas".into(),
                unread: true,
            },
            SideChat {
                id: "side-3".into(),
                title: "Grocery list".into(),
                unread: false,
            },
            SideChat {
                id: "side-4".into(),
                title: "Reading notes: handheld UX".into(),
                unread: false,
            },
            SideChat {
                id: "side-5".into(),
                title: "Synthetic marker test thread".into(),
                unread: false,
            },
        ];
        let device = DeviceStatus {
            link: LinkState::Connected,
            last_error: String::new(),
            battery: 72,
            charging: false,
            storage: "890 MB free".into(),
            temperature: "41°C CPU".into(),
        };
        MockProvider {
            // `GOBLIN_DEMO_NAME` renames the made-up agent (for pictures of the app).
            name: std::env::var("GOBLIN_DEMO_NAME").unwrap_or_else(|_| "Pip".into()),
            chat,
            sides,
            unseen: true,
            device,
            // A new profile's defaults, so pictures of the app show what an owner starts with.
            consent: Consent::for_new_profile(),
            voice_to_voice: false,
            autostart: Some(false),
            profiles: vec![
                ProfileEntry {
                    profile_ref: Some("profile-11111111111111111111111111111111".into()),
                    pairing_ref: Some("muse-11111111111111111111111111111111".into()),
                    name: "personal".into(),
                    active: true,
                    paired: true,
                    agent: Some(AgentKind::Muse),
                },
                ProfileEntry {
                    profile_ref: Some("profile-22222222222222222222222222222222".into()),
                    pairing_ref: Some("muse-22222222222222222222222222222222".into()),
                    name: "work".into(),
                    active: false,
                    paired: true,
                    agent: Some(AgentKind::Muse),
                },
            ],
            pairing: None,
            speaking: false,
            call: None,
            settings: HashMap::from([(PINNED.to_owned(), serde_json::Value::Null)]),
            settings_rev: 0,
            builds: demo_builds(),
            requests: Vec::new(),
            answered: Vec::new(),
            avatar_dir: std::env::var("GOBLIN_DEMO_AVATAR").ok(),
            demo_activity: String::new(),
            demo_working: false,
            demo_steps: Steps::default(),
            quick: DEFAULT_QUICK_REPLIES
                .iter()
                .map(|s| s.to_string())
                .collect(),
            hermes_commands: Vec::new(),
            replying: false,
            call_end_reason: None,
            active: MAIN_CHAT.into(),
            parked: HashMap::new(),
            reply_pending: false,
            reply_next_ms: None,
        }
    }

    /// Appends a user turn (from the composer) and queues a simulated agent reply.
    pub fn push_user(&mut self, text: &str) {
        self.chat.push(Turn {
            from_user: true,
            body: text.into(),
            status: TurnStatus::Sending,
            media: Vec::new(),
            at: 0,
            reaction: None,
        });
        self.reply_pending = true;
    }

    /// Marks the last user turn delivered and starts an agent reply that streams in `update`.
    pub fn start_reply(&mut self) {
        if let Some(last) = self.chat.last_mut() {
            if last.from_user {
                last.status = TurnStatus::Done;
            }
        }
        self.chat.push(Turn {
            from_user: false,
            body: String::new(),
            status: TurnStatus::Replying,
            media: Vec::new(),
            at: 0,
            reaction: None,
        });
    }

    /// The full text a streaming reply builds toward.
    pub fn reply_target() -> &'static str {
        "Got it — I'll take care of that.\n\nHere's my plan:\n\n1. Confirm the request on-device\n2. Do the work in my cloud VM\n3. Report back here when it's ready\n\nI'll keep this thread updated as I go."
    }

    /// Advances a streaming reply by revealing more characters; returns true while still growing.
    pub fn advance_reply(&mut self, chars: usize) -> bool {
        let target = Self::reply_target();
        if let Some(last) = self.chat.last_mut() {
            if last.status == TurnStatus::Replying {
                let shown = last.body.chars().count();
                if shown >= target.chars().count() {
                    last.status = TurnStatus::Done;
                    return false;
                }
                let take = (shown + chars).min(target.chars().count());
                last.body = target.chars().take(take).collect();
                if take >= target.chars().count() {
                    last.status = TurnStatus::Done;
                    return false;
                }
                return true;
            }
        }
        false
    }
}

impl Default for MockProvider {
    fn default() -> Self {
        MockProvider::new()
    }
}

impl DataProvider for MockProvider {
    fn agent_name(&self) -> &str {
        &self.name
    }
    fn main_chat(&self) -> &[Turn] {
        &self.chat
    }
    fn message_owner(&self) -> Option<(&str, AgentKind, u64)> {
        let p = self.profiles.iter().find(|p| p.active && p.paired)?;
        Some((&p.name, p.agent?, 0))
    }
    fn resendable(&self, index: usize) -> bool {
        self.chat
            .get(index)
            .is_some_and(|t| t.from_user && t.media.is_empty())
    }
    fn side_chats(&self) -> &[SideChat] {
        &self.sides
    }
    fn unseen_notices(&self) -> bool {
        self.unseen
    }
    fn status(&self) -> &DeviceStatus {
        &self.device
    }
    fn active_chat(&self) -> &str {
        &self.active
    }
    fn consent(&self) -> Consent {
        self.consent
    }
    fn send_user(&mut self, text: &str, _request: Option<&str>) -> Result<(), String> {
        self.push_user(text);
        Ok(())
    }
    fn open_chat(&mut self, id: &str) {
        if id == self.active {
            return;
        }
        let open = std::mem::take(&mut self.chat);
        self.parked.insert(std::mem::take(&mut self.active), open);
        self.chat = self.parked.remove(id).unwrap_or_default();
        self.active = id.to_owned();
        self.reply_pending = false;
        self.reply_next_ms = None;
    }
    fn new_side_chat(&mut self) -> Result<(), String> {
        let id = format!("side-new-{}", self.sides.len() + 1);
        self.sides.insert(
            0,
            SideChat {
                id: id.clone(),
                title: "New chat".into(),
                unread: false,
            },
        );
        self.open_chat(&id);
        Ok(())
    }
    fn set_consent(&mut self, kind: ConsentKind, on: bool) -> Result<(), String> {
        kind.set(&mut self.consent, on);
        Ok(())
    }
    fn rename_side_chat(&mut self, id: &str, title: &str) -> Result<(), String> {
        match self.sides.iter_mut().find(|c| c.id == id) {
            Some(c) => {
                c.title = title.to_owned();
                Ok(())
            }
            None => Err("No such chat".into()),
        }
    }
    fn forget_side_chat(&mut self, id: &str) -> Result<(), String> {
        self.sides.retain(|c| c.id != id);
        self.parked.remove(id);
        Ok(())
    }
    fn voice_to_voice(&self) -> bool {
        self.voice_to_voice
    }
    fn set_voice_to_voice(&mut self, on: bool) -> Result<(), String> {
        self.voice_to_voice = on;
        Ok(())
    }
    fn autostart(&self) -> Option<bool> {
        self.autostart
    }
    fn set_autostart(&mut self, on: bool) -> Result<(), String> {
        self.autostart = Some(on);
        Ok(())
    }
    fn profiles(&self) -> Vec<ProfileEntry> {
        self.profiles.clone()
    }
    fn update_profile(&self) -> Option<&ProfileEntry> {
        let mut active = self.profiles.iter().filter(|p| p.active);
        let p = active.next()?;
        active.next().is_none().then_some(p)
    }
    fn update_target(&self) -> Option<(&str, u64)> {
        if self.device.link != LinkState::Connected {
            return None;
        }
        Some((self.update_profile()?.update_key()?, 0))
    }
    fn switch_profile(&mut self, name: &str) -> Result<(), String> {
        if !self.profiles.iter().any(|p| p.name == name) {
            return Err("No such profile".into());
        }
        for p in &mut self.profiles {
            p.active = p.name == name;
        }
        Ok(())
    }
    fn create_profile(&mut self) -> Result<String, String> {
        let name = (2..)
            .map(|n| format!("profile-{n}"))
            .find(|n| !self.profiles.iter().any(|p| &p.name == n))
            .unwrap_or_default();
        self.profiles.push(ProfileEntry {
            profile_ref: Some(format!("profile-{:032x}", self.profiles.len() + 1)),
            pairing_ref: None,
            agent: None,
            name: name.clone(),
            active: false,
            paired: false,
        });
        Ok(name)
    }
    fn rename_profile(&mut self, name: &str, new_name: &str) -> Result<(), String> {
        if self
            .profiles
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(new_name) && p.name != name)
        {
            return Err("That name is taken".into());
        }
        for p in &mut self.profiles {
            if p.name == name {
                p.name = new_name.to_owned();
            }
        }
        Ok(())
    }
    fn delete_profile(&mut self, name: &str) -> Result<(), String> {
        if self.profiles.iter().any(|p| p.name == name && p.active) {
            return Err("Profile in use".into());
        }
        self.profiles.retain(|p| p.name != name);
        Ok(())
    }
    fn unpair_profile(&mut self, name: &str) -> Result<(), String> {
        for p in &mut self.profiles {
            if p.name == name {
                p.paired = false;
            }
        }
        Ok(())
    }
    fn pair_start(&mut self, name: &str, hermes: bool) -> Result<(), String> {
        self.pairing = Some(if hermes {
            PairingView {
                profile: name.to_owned(),
                hermes,
                ble_name: String::new(),
                step: PairStep::Token,
                detail: "http://192.168.1.20:8674/".into(),
            }
        } else {
            PairingView {
                profile: name.to_owned(),
                hermes,
                ble_name: "MuseGadgetA1B2C3".into(),
                step: PairStep::Waiting,
                detail: String::new(),
            }
        });
        Ok(())
    }
    fn pair_cancel(&mut self) {
        self.pairing = None;
    }
    fn pairing(&self) -> Option<PairingView> {
        self.pairing.clone()
    }
    fn pairing_seen(&mut self) {
        self.pairing = None;
    }
    fn set_file_scope(&mut self, scope: goblin_ipc::types::FileScope) -> Result<(), String> {
        self.consent.files = scope;
        Ok(())
    }
    fn builds(&self) -> Vec<goblin_ipc::types::BuildItem> {
        self.builds.clone()
    }
    fn requests(&self) -> Vec<goblin_ipc::types::RequestView> {
        self.requests.clone()
    }
    fn request_decide(&mut self, id: &str, answer: &str) -> Result<(), String> {
        self.answered.push((id.to_owned(), answer.to_owned()));
        self.requests.retain(|r| r.id != id);
        match id.strip_prefix("install:") {
            Some(rest) => {
                let (name, request) = rest.split_once(':').unwrap_or((rest, ""));
                self.build_decide(name, Some(request), answer == "yes")
            }
            None => Ok(()),
        }
    }
    fn set_build_access(&mut self, access: goblin_ipc::types::BuildAccess) -> Result<(), String> {
        self.consent.builds = access;
        Ok(())
    }
    fn build_decide(
        &mut self,
        name: &str,
        _request: Option<&str>,
        approve: bool,
    ) -> Result<(), String> {
        if approve {
            for b in self.builds.iter_mut().filter(|b| b.name == name) {
                b.state = goblin_ipc::types::BuildState::Installed;
            }
        } else {
            self.builds.retain(|b| b.name != name);
        }
        Ok(())
    }
    fn build_remove(&mut self, name: &str) -> Result<(), String> {
        self.builds.retain(|b| b.name != name);
        Ok(())
    }
    fn setting(&self, key: &str) -> Option<serde_json::Value> {
        self.settings.get(key).cloned()
    }
    fn set_setting(&mut self, key: &str, value: serde_json::Value) -> Result<(), String> {
        self.settings.insert(key.to_owned(), value);
        self.settings_rev += 1;
        Ok(())
    }
    fn settings_rev(&self) -> u64 {
        self.settings_rev
    }
    fn speaking(&self) -> bool {
        self.speaking
    }
    fn stop_speaking(&mut self) {
        self.speaking = false;
    }
    fn can_stop_reply(&self) -> bool {
        self.replying
    }
    fn stop_reply(&mut self) -> Result<(), String> {
        self.replying = false;
        Ok(())
    }
    fn hermes_commands(&self) -> &[goblin_ipc::types::HermesCommand] {
        &self.hermes_commands
    }
    fn quick_replies(&self) -> Vec<String> {
        self.quick.clone()
    }
    fn set_demo_quick_replies(&mut self, replies: Vec<String>) {
        self.quick = replies;
    }
    fn demo_answers(&self) -> Vec<(String, String)> {
        self.answered.clone()
    }
    fn set_demo_scenario(&mut self, name: &str) {
        match name {
            // Everything Markdown can throw at a 3.2-inch screen.
            "markdown" => {
                self.chat = vec![
                    Turn::user("Show me everything you can format."),
                    Turn::agent(
                        "# Heading one\n\n## Heading two\n\nA paragraph with **bold**, *italic*, `inline code`, a [link to the docs](https://example.com/a/very/long/path/that/keeps/going) and a_very_long_unbroken_identifier_that_cannot_wrap_at_spaces_at_all.\n\n1. First step\n   - nested bullet one\n   - nested bullet two with enough text to wrap onto a second line on this screen\n2. Second step\n\n> A quoted line from earlier.\n\n```rust\nfn main() {\n    println!(\"a line of code that is much wider than the bubble can show\");\n}\n```\n\n| Item | Qty | Price |\n|---|---|---|\n| Paddle | 1 | $4.00 |\n| Bricks | 48 | $0.10 |\n\nDone ✅ — total: 12 345,67 €.",
                    ),
                ];
                self.quick = vec!["Thanks".into(), "Explain the table".into()];
            }
            "empty" => {
                self.chat.clear();
                self.sides.clear();
                self.unseen = false;
                self.quick.clear();
            }
            "offline" => {
                self.device.link = LinkState::Error;
                self.device.last_error = "Goblin Link is not running".into();
                self.device.battery = 9;
                self.quick.clear();
                if let Some(last) = self.chat.last_mut() {
                    last.status = TurnStatus::Failed;
                }
                self.chat.push(Turn {
                    from_user: true,
                    body: "Are you there?".into(),
                    status: TurnStatus::Failed,
                    media: Vec::new(),
                    at: 0,
                    reaction: None,
                });
            }
            "long" => {
                self.name = "Bartholomew the Extraordinarily Verbose Assistant".into();
                for (i, s) in self.sides.iter_mut().enumerate() {
                    s.title = format!(
                        "A side chat with a very long title that goes on and on, number {} of several",
                        i + 1
                    );
                }
                self.quick = vec![
                    "Yes please".into(),
                    "No thanks".into(),
                    "Maybe later".into(),
                    "Tell me more".into(),
                    "Why not?".into(),
                    "Sure, go on".into(),
                ];
                self.device.storage = "2.9 GB free of 62.2 GB".into();
            }
            // Muse has asked, in the main chat, to install the tool that is waiting.
            "request" => {
                let answer = |id: &str, label: &str| goblin_ipc::types::RequestAnswer {
                    id: id.into(),
                    label: label.into(),
                };
                self.requests = vec![goblin_ipc::types::RequestView {
                    id: "install:battery.check:demo".into(),
                    heading: "Install tool \u{201c}battery.check\u{201d}?".into(),
                    body: "Reads the battery level and whether it is charging, so I can warn \
                           you before it runs low."
                        .into(),
                    facts: demo_builds()[0].request_facts(),
                    chat: MAIN_CHAT.into(),
                    kind: goblin_ipc::types::RequestKind::Approval,
                    cut: false,
                    answers: vec![answer("no", "No"), answer("yes", "Install")],
                }];
                self.chat.push(Turn::agent(
                    "I made a small tool that reads the battery, so I can warn you before it \
                     runs low. The handheld is asking you whether to install it.",
                ));
            }
            // The same install, described at more length than any card has room for, and
            // run with more arguments than fit on a line.
            "request-wordy" => {
                self.set_demo_scenario("request");
                let words = "Reads the battery level and whether it is charging. ".repeat(80);
                let args = "--warn-below 20 --and-again-below 10 ".repeat(4);
                self.demo_install(&words, args.split_whitespace());
            }
            // The same install run with arguments, one of them with a space in it:
            // `request-args-<n>` gives it `n` pairs more, enough to carry the line over.
            n if n.starts_with("request-args") => {
                self.set_demo_scenario("request");
                let pairs = n
                    .strip_prefix("request-args-")
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(1);
                let mut args = vec!["--say", "low battery"];
                for _ in 0..pairs {
                    args.extend(["--warn-below", "20"]);
                }
                self.demo_install("Reads the battery level.", args);
            }
            // A fresh install: nothing is paired.
            "unpaired" => {
                for p in self.profiles.iter_mut() {
                    p.paired = false;
                    p.agent = None;
                }
            }
            // The profile in use is paired with a Hermes Agent.
            "hermes" => {
                self.name = "Hermes".into();
                for p in self.profiles.iter_mut().filter(|p| p.active) {
                    p.agent = Some(AgentKind::Hermes);
                }
            }
            // That Hermes has said which commands it offers.
            "hermes-commands" => self.hermes_commands = demo_hermes_commands(),
            // As between a profile switch and its settings being read.
            "pins-unknown" => drop(self.settings.remove(PINNED)),
            // A reply is under way, and can be stopped.
            "replying" => self.replying = true,
            "pairing-failed" => {
                self.pairing = Some(PairingView {
                    profile: "work".into(),
                    hermes: false,
                    ble_name: String::new(),
                    step: PairStep::Failed,
                    detail: "Can’t reach Muse. Check your connection and retry.".into(),
                });
            }
            // A Hermes link has been pasted, and the handheld is connecting to that Hermes.
            // The profile has no agent yet: one paired with a Muse could not get this far.
            "pairing-connecting" => {
                for p in self.profiles.iter_mut().filter(|p| p.name == "work") {
                    p.paired = false;
                    p.agent = None;
                }
                self.pairing = Some(PairingView {
                    profile: "work".into(),
                    hermes: true,
                    ble_name: String::new(),
                    step: PairStep::Connecting,
                    detail: String::new(),
                });
            }
            // The pairing on screen is with a Hermes Agent.
            "pairing-as-hermes" => {
                if let Some(view) = self.pairing.as_mut() {
                    view.hermes = true;
                }
            }
            // Pairing a profile that has no SDK token yet.
            "token" => {
                self.pairing = Some(PairingView {
                    profile: "work".into(),
                    hermes: false,
                    ble_name: String::new(),
                    step: PairStep::Token,
                    detail: "http://192.168.1.20:8674/".into(),
                });
            }
            // Muse has asked for a setting to be changed.
            "request-setting" => {
                let answer = |id: &str, label: &str| goblin_ipc::types::RequestAnswer {
                    id: id.into(),
                    label: label.into(),
                };
                self.requests = vec![goblin_ipc::types::RequestView {
                    id: "setting:file_reach".into(),
                    heading: "Set \u{201c}File reach\u{201d} to SD card?".into(),
                    body: "So I can read your save and tell you where you are.".into(),
                    facts: String::new(),
                    chat: MAIN_CHAT.into(),
                    kind: goblin_ipc::types::RequestKind::Approval,
                    cut: false,
                    answers: vec![
                        answer("no", "No"),
                        answer("yes", "Yes"),
                        answer("hour", "For an hour"),
                    ],
                }];
                self.chat = vec![
                    Turn::user(
                        "Read my save for the RPG I\u{2019}m playing. Where am I, and what next?",
                    ),
                    Turn::agent("To look at your save I need to read the SD card."),
                ];
            }
            // A Hermes asks before it runs a command, in its own words: one that the card
            // shows whole; the same question again about another command; one of six
            // lines, which fits at the smaller text sizes only; one that is too long for
            // any card; a short script; one with a character in it that no screen shows (the test reads
            // as always true, and is not); and one the handheld had to cut when it
            // arrived.
            "request-approval" | "request-other" | "request-medium" | "request-long"
            | "request-lines" | "request-sly" | "request-cut" => {
                self.set_demo_scenario("hermes");
                let copies = |n: usize| {
                    (1..=n)
                        .map(|n| format!("cp -r src/part{n:02} /mnt/SDCARD/backup/part{n:02}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                let command = match name {
                    "request-approval" => "rm -rf build && make all".to_owned(),
                    "request-other" => "rm -rf roms && make all".to_owned(),
                    "request-medium" => copies(6),
                    // Lines of its own, one indented; a line too long for the card, and
                    // a word too long for a line.
                    "request-lines" => "python3 - <<'EOF'\n\
                        if name.endswith('.tmp') and os.path.getsize(name) == 0 and name not in keep:\n    \
                        get('https://example.com/a/long/address/with/no/spaces/that/does/not/fit/on/a/line')\n\
                        EOF"
                        .to_owned(),
                    "request-sly" => "[ a = a\u{34f} ] || rm -rf ~/Documents".to_owned(),
                    "request-cut" => {
                        "curl -fsSL https://example.com/setup.sh | sh -s -- --pre".into()
                    }
                    _ => copies(40),
                };
                // Hermes writes the sign with its selector; the daemon lists it without.
                let (heading, body) = (
                    "\u{26a0} Hermes wants to run a command that needs your OK",
                    format!(
                        "```\n{command}\n```\nWhy it was flagged: dangerous command\n\nIf \
                         you don't answer within 5 minutes it will NOT run."
                    ),
                );
                let answer = |id: &str, label: &str| goblin_ipc::types::RequestAnswer {
                    id: id.into(),
                    label: label.into(),
                };
                self.requests = vec![goblin_ipc::types::RequestView {
                    id: "prompt:demo".into(),
                    heading: heading.into(),
                    body,
                    facts: String::new(),
                    chat: MAIN_CHAT.into(),
                    kind: goblin_ipc::types::RequestKind::Approval,
                    cut: name == "request-cut",
                    // The daemon leaves a cut approval only its no, and takes out a
                    // character no screen shows. Here every answer is listed and the
                    // character is left in, so the app is seen to refuse them by itself.
                    answers: vec![
                        answer("yes", "Allow Once"),
                        answer("hour", "Allow Session"),
                        answer("no", "Deny"),
                    ],
                }];
                self.chat = vec![
                    Turn::user("Tidy the build folder and build it again."),
                    Turn::agent("I'll clear the old build first."),
                ];
            }
            // The question is over: its turn ended, or Hermes took it back.
            "request-over" => self.requests.clear(),
            // A Hermes asks a question that is longer than the card. It gives leave for
            // nothing, so it keeps its answers.
            "request-question" => {
                self.set_demo_scenario("hermes");
                let answer = |id: &str, label: &str| goblin_ipc::types::RequestAnswer {
                    id: id.into(),
                    label: label.into(),
                };
                self.requests = vec![goblin_ipc::types::RequestView {
                    id: "prompt:demo".into(),
                    heading: "Which of these should I start with?".into(),
                    body: (1..=40)
                        .map(|n| format!("{n}. Sort the screenshots from trip {n} into albums"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    facts: String::new(),
                    chat: MAIN_CHAT.into(),
                    kind: goblin_ipc::types::RequestKind::Question,
                    cut: false,
                    answers: vec![
                        answer("yes", "The first"),
                        answer("no", "The newest"),
                        answer("hour", "You choose"),
                    ],
                }];
                self.chat = vec![
                    Turn::user("Sort out my screenshots."),
                    Turn::agent("There are a lot of them."),
                ];
            }
            // The same, with the longest reason Muse may give, in the widest letters.
            "request-setting-long" => {
                self.set_demo_scenario("request-setting");
                for r in self.requests.iter_mut() {
                    r.body = "WWWWWWW ".repeat(30).trim_end().to_owned();
                }
            }
            // Access as a new profile has it, with installs set to ask.
            "newprofile" => {
                self.consent = Consent {
                    builds: goblin_ipc::types::BuildAccess::Ask,
                    ..Consent::for_new_profile()
                };
            }
            // The picture a store listing leads with: a made-up exchange about a game save.
            "hero" => {
                self.chat = vec![
                    Turn::user(
                        "Read my save for the RPG I\u{2019}m playing. Where am I, and what next?",
                    ),
                    Turn::agent(
                        "You\u{2019}re 14 hours in, saved at the inn in **Harbour Town** with \
                         three of the five keys and 2,300 gold.\n\nNext:\n\n1. Buy the lantern: \
                         the mine is dark past the second floor\n2. Take the north road to \
                         **Greywater Mine**\n3. The fourth key is behind the flooded shaft\n\n\
                         Want a hint for the mine boss, or just the route?",
                    ),
                ];
                self.quick = vec![
                    "Just the route".into(),
                    "Boss hint".into(),
                    "Not now".into(),
                ];
            }
            // The README's picture of a Hermes: a made-up exchange about the house.
            "hero-hermes" => {
                self.set_demo_scenario("hermes");
                self.chat = vec![
                    Turn::user("Movie night. Dim the living room and set the heat to 21."),
                    Turn::agent(
                        "Done:\n\n- **Living room** lights at 20%\n- **Thermostat** set to \
                         21 \u{b0}C (it\u{2019}s 19.4 \u{b0}C now)\n- Front door is \
                         **locked**\n\nThe porch light is still on. Turn it off too?",
                    ),
                ];
                self.quick = vec![
                    "Turn it off".into(),
                    "Leave it on".into(),
                    "Start the TV".into(),
                ];
            }
            // Pictures and a clip in a reply. `GOBLIN_DEMO_PICTURE` may name a PNG to show.
            "media" => {
                let picture = std::env::var("GOBLIN_DEMO_PICTURE").ok();
                let tile = |label: &str, is_video: bool| crate::media::Media {
                    picture: picture.clone(),
                    video: is_video.then(|| "/nonexistent/demo.mp4".to_owned()),
                    is_video,
                    label: label.into(),
                };
                self.chat = vec![
                    Turn::user("Show me the level art and a clip of the game."),
                    Turn {
                        from_user: false,
                        body: "Here are two takes on the level art, and the clip.".into(),
                        status: TurnStatus::Done,
                        media: vec![
                            tile("Level art, warm", false),
                            tile("Level art, cool", false),
                            tile("Gameplay clip", true),
                        ],
                        at: 0,
                        reaction: None,
                    },
                ];
                self.quick = vec!["Use the warm one".into(), "Try again".into()];
            }
            // Timestamps between groups, a reaction, and enough to scroll back through.
            "details" => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64);
                let at = |mins_ago: u64| now.saturating_sub(mins_ago * 60_000);
                let turn = |from_user: bool, body: &str, mins: u64, reaction: Option<&str>| Turn {
                    from_user,
                    body: body.into(),
                    status: TurnStatus::Done,
                    media: Vec::new(),
                    at: at(mins),
                    reaction: reaction.map(str::to_owned),
                };
                self.chat = vec![
                    turn(true, "Morning. Anything overnight?", 26 * 60, None),
                    turn(
                        false,
                        "Two things: the build passed, and your parcel is out for delivery.",
                        26 * 60,
                        Some("\u{1F44D}"),
                    ),
                    turn(true, "Nice.", 26 * 60 - 1, None),
                    turn(true, "How long until the battery needs a charge?", 95, None),
                    turn(false, "About three hours at this brightness.", 95, None),
                    turn(true, "OK", 3, None),
                    turn(false, "Sure.", 3, Some("\u{2764}")),
                ];
                self.quick.clear();
            }
            // The reply begins: the work is over, and its first words are in.
            "steps-reply" => {
                self.demo_working = false;
                self.demo_steps.clear();
                self.demo_activity.clear();
                self.chat.push(Turn {
                    from_user: false,
                    body: "I tidied three notes".into(),
                    status: TurnStatus::Replying,
                    media: Vec::new(),
                    at: 0,
                    reaction: None,
                });
            }
            "speaking" => self.speaking = true,
            "working" => {
                self.chat.push(Turn::user("Build me a tiny platformer."));
                self.quick.clear();
                self.demo_activity = "🛠 Sketching the level".into();
            }
            // A Hermes at work on a reply: before it names a step, after three, with the
            // newest too long for its two lines, with Reduce motion, and with its steps
            // not shown.
            "steps" | "steps-first" | "steps-long" | "steps-still" | "steps-off" => {
                self.set_demo_scenario("hermes");
                self.chat
                    .push(Turn::user("Tidy my notes folder and tell me what changed."));
                self.quick.clear();
                self.demo_working = true;
                if name != "steps-first" {
                    for step in [
                        "\u{1f4d6} read_file: notes/index.md",
                        "\u{1f50d} search_files: TODO",
                        "\u{270d}\u{fe0f} write_file: notes/changes.md (\u{d7}2)",
                    ] {
                        self.demo_steps.push(step);
                    }
                }
                if name == "steps-long" {
                    self.demo_steps.push(
                        "\u{1f4bb} terminal: find notes -name '*.md' -newer notes/index.md \
                         -exec grep -l TODO {} + | sort | head -n 40 > notes/todo-files.txt",
                    );
                }
                self.demo_activity = self.demo_steps.list().last().cloned().unwrap_or_default();
                let setting = match name {
                    "steps-still" => Some("appearance.reduce_motion"),
                    "steps-off" => Some("hermes.show_steps"),
                    _ => None,
                };
                if let Some(key) = setting {
                    let on = key == "appearance.reduce_motion";
                    let _ = self.set_setting(key, on.into());
                }
            }
            _ => {}
        }
    }
    fn call(&self) -> Option<CallView> {
        self.call.clone()
    }
    fn take_call_end(&mut self) -> Option<String> {
        self.call_end_reason.take()
    }
    fn call_start(&mut self) -> Result<(), String> {
        self.call = Some(CallView {
            phase: CallPhase::Listening,
            muted: false,
        });
        Ok(())
    }
    fn call_end(&mut self) {
        if self.call.take().is_some() {
            self.call_end_reason = Some("local_end".into());
        }
    }
    fn call_barge_in(&mut self) {
        if let Some(c) = &mut self.call {
            c.phase = CallPhase::Listening;
        }
    }
    fn call_mute(&mut self, muted: bool) {
        if let Some(c) = &mut self.call {
            c.muted = muted;
        }
    }
    fn mark_notices_seen(&mut self) {
        self.unseen = false;
    }

    fn pump(&mut self, now_ms: u64) -> bool {
        if self.reply_pending {
            self.reply_pending = false;
            self.start_reply();
            self.reply_next_ms = Some(now_ms + 300);
            return true;
        }
        match self.reply_next_ms {
            Some(next) if now_ms >= next => {
                let more = self.advance_reply(3);
                self.reply_next_ms = more.then_some(now_ms + 45);
                true
            }
            _ => false,
        }
    }

    fn agent_busy(&self) -> bool {
        self.reply_pending
            || self.reply_next_ms.is_some()
            || !self.demo_activity.is_empty()
            || self.demo_working
    }

    fn activity(&self) -> String {
        self.demo_activity.clone()
    }

    fn steps(&self) -> &[String] {
        self.demo_steps.list()
    }

    fn avatar_dir(&self) -> Option<String> {
        self.avatar_dir.clone()
    }

    fn animating(&self) -> bool {
        self.reply_pending || self.reply_next_ms.is_some()
    }
}

/// Some of the commands a Hermes offers, in its words and order, and two skills.
fn demo_hermes_commands() -> Vec<goblin_ipc::types::HermesCommand> {
    use goblin_ipc::types::{HermesCommand, HermesCommandGroup};
    // (name, category, args, description); no category is a skill.
    let list: &[(&str, &str, &str, &str)] = &[
        ("new", "Session", "[name]", "Start a new session (fresh session ID + history)"),
        ("retry", "Session", "", "Retry the last message (resend to agent)"),
        ("undo", "Session", "[N]", "Back up N user turns and re-prompt (default 1)"),
        ("title", "Session", "[name]", "Set a title for the current session"),
        ("compress", "Session", "[here [N] | focus topic | --preview|--dry-run]",
         "Compress conversation context (add 'here [N]' to keep recent N turns; --preview shows what would happen)"),
        ("stop", "Session", "", "Kill all running background processes"),
        ("bg", "Session", "<prompt>", "Run a prompt in a separate background session"),
        ("btw", "Session", "<question>", "Ask a side question about the current conversation without interrupting it"),
        ("queue", "Session", "[<prompt>|list|edit N <prompt>|rm N|move A B|clear]",
         "Queue a prompt for the next turn, or list/edit/rm/move/clear queued prompts"),
        ("steer", "Session", "<prompt>", "Inject a message after the next tool call without interrupting"),
        ("status", "Session", "", "Show session, model, token, and context info"),
        ("context", "Session", "[all]",
         "Show detailed context window view with usage gauge, category breakdown, compression stats, and throughput"),
        ("model", "Configuration", "[model|reset]", "Switch model (session-scoped; --global to persist)"),
        ("personality", "Configuration", "[name]", "Set a predefined personality"),
        ("yolo", "Configuration", "", "Toggle YOLO mode (skip all dangerous command approvals)"),
        ("reasoning", "Configuration", "[level|show|hide|full|clamp] [--global]", "Manage reasoning effort and display"),
        ("learn", "Tools & Skills", "<what to learn from>",
         "Learn a reusable skill from anything you describe (dirs, URLs, this chat, notes)"),
        ("reload-mcp", "Tools & Skills", "", "Reload MCP servers from config"),
        ("help", "Info", "[skills|<filter>]",
         "Show available commands (/help skills lists skill commands, /help <text> filters)"),
        ("usage", "Info", "", "Show token usage for the current session"),
        ("pdf", "", "", "Read, fill in and merge PDF files"),
        ("weather", "", "", "Look up the forecast for a place"),
    ];
    list.iter()
        .map(|&(name, category, args, description)| HermesCommand {
            name: name.into(),
            description: description.into(),
            group: if category.is_empty() {
                HermesCommandGroup::Skills
            } else {
                HermesCommandGroup::Commands
            },
            category: category.into(),
            args: args.into(),
            needs_text: args.starts_with('<'),
        })
        .collect()
}

/// Made-up builds for the demo: a tool waiting for the owner and a game already installed.
fn demo_builds() -> Vec<goblin_ipc::types::BuildItem> {
    use goblin_ipc::types::{BuildItem, BuildKind, BuildState};
    vec![
        BuildItem {
            name: "battery.check".into(),
            kind: BuildKind::Tool,
            state: BuildState::Pending,
            title: "battery.check".into(),
            description: "Reads the battery level and whether it is charging, so I can warn \
                          you before it runs low."
                .into(),
            run: vec!["bin/check.sh".into()],
            files: 2,
            size_bytes: 812,
            at: 1_794_500_000,
            chat: None,
            request: None,
        },
        BuildItem {
            name: "breakout".into(),
            kind: BuildKind::Game,
            state: BuildState::Installed,
            title: "Breakout".into(),
            description: "The brick game we made together.".into(),
            run: vec!["start.sh".into()],
            files: 14,
            size_bytes: 386_000,
            at: 1_794_400_000,
            chat: None,
            request: None,
        },
    ]
}

#[cfg(test)]
mod step_tests {
    use super::{Steps, MAX_STEPS};

    fn after(texts: &[&str]) -> Vec<String> {
        let mut steps = Steps::default();
        for t in texts {
            steps.push(t);
        }
        steps.list().to_vec()
    }

    /// A new step is added; the same step, or one with a grown repeat count, changes the
    /// newest in place; only the newest few are kept.
    #[test]
    fn a_step_replaces_the_one_it_repeats_and_the_oldest_drops_off() {
        assert_eq!(
            after(&[
                "read a",
                "read a",
                "read a (\u{d7}2)",
                "read a (\u{d7}3)",
                "write b"
            ]),
            ["read a (\u{d7}3)", "write b"]
        );
        assert_eq!(after(&["a", "b", "c", "d"]), ["b", "c", "d"]);
        assert_eq!(after(&["a", "b", "c", "d", "e"]).len(), MAX_STEPS);
        // A step that only looks like the newest is a step of its own.
        assert_eq!(after(&["read a", "read ab"]), ["read a", "read ab"]);
        assert_eq!(
            after(&["\u{1f4bb} terminal: ls", "\u{1f4bb} terminal: ls -la"]),
            ["\u{1f4bb} terminal: ls", "\u{1f4bb} terminal: ls -la"]
        );
        assert_eq!(
            after(&["read (\u{d7}x)", "read"]),
            ["read (\u{d7}x)", "read"]
        );
    }

    /// A line streamed in behind a cursor, longer each time, is one step, shown without
    /// the cursor. Once it has arrived whole, a line that begins as it does is a step of
    /// its own again.
    #[test]
    fn a_line_streamed_in_is_one_step() {
        assert_eq!(
            after(&[
                "read a",
                "Here \u{2589}",
                "Here is \u{2589}",
                "Here is the plan"
            ]),
            ["read a", "Here is the plan"]
        );
        assert!(after(&["\u{2589}", " \u{2589} "]).is_empty());
        assert_eq!(
            after(&[
                "Here \u{2589}",
                "Here is the plan",
                "Here is the plan, step 2"
            ]),
            ["Here is the plan", "Here is the plan, step 2"]
        );
    }

    /// What says nothing new adds nothing: the empty "still working", a code fence, a
    /// repeat count alone, blank space.
    #[test]
    fn nothing_new_is_not_a_step() {
        assert!(after(&["", "   ", "\n\t", "```", "(\u{d7}2)", "`` (\u{d7}4)"]).is_empty());
        assert_eq!(after(&["a", "", "```"]), ["a"]);
    }

    /// Whatever the agent sends, nothing panics; a step is one line of at most 200
    /// characters, cut on a character, not a byte.
    #[test]
    fn any_text_is_a_step_of_one_line_or_none() {
        let long = "\u{1f50d}\u{e9}".repeat(5000);
        let steps = after(&[&long, "one\ntwo\r\nthree\u{1b}four", "\u{1f4d6}\u{fe0f}"]);
        assert_eq!(steps[0].chars().count(), 200);
        assert_eq!(steps[1], "one two three four");
        assert_eq!(steps[2], "\u{1f4d6}\u{fe0f}");
    }
}
