//! The device-session manager: token refresh, VM lookup, connect, and
//! reconnect with capped exponential backoff (port of `service.py`).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use goblin_ipc::types::LinkState;
use goblin_store::profiles::{Pairing, Profile, Secret};
use muse_link::{api, LinkError, LinkSession, Outcome, SessionConfig};

use crate::daemon::{DaemonRunner, DaemonState};
use crate::wake::{self, Verdict, WakeGate};

/// The Muse API base and the Noise host for a saved pairing. A saved server that is not one
/// of Muse's (`muse_link::hosts`: a pairing file from before that check, or one changed by
/// hand) is not sent the tokens: the default is used in its place.
fn servers(pairing: &goblin_store::profiles::Pairing) -> (String, String) {
    use muse_link::hosts;
    let mut api = pairing.api_url_v2.as_deref().unwrap_or("");
    if !hosts::api_allowed(api) {
        log::warn!("the saved Muse API server is not one of Muse's; using the default");
        api = "";
    }
    let mut noise = pairing.noise_host.as_deref().unwrap_or("");
    if !hosts::noise_allowed(noise) {
        log::warn!("the saved Noise host is not Muse's; using the default");
        noise = "";
    }
    let noise = if noise.is_empty() {
        hosts::NOISE_HOST
    } else {
        noise
    };
    (api::api_root(api), noise.to_owned())
}
const BACKOFF_BASE_S: f64 = 2.0;
const BACKOFF_MAX_S: f64 = 60.0;
pub(crate) const AUTH_BACKOFF_MIN_S: f64 = 15.0;
pub(crate) const HEALTHY_SESSION_S: f64 = 30.0;
pub(crate) const HEALTHY_RECONNECT_S: f64 = 1.0;
pub(crate) const UNPAIRED_POLL_S: f64 = 30.0;
/// Longest wait between attempts while Muse's side answers with a server error.
const UNANSWERED_RETRY_S: f64 = 10.0;
const TOKEN_REFRESH_AGE_S: u64 = 3 * 3600;
const TOKEN_RETRY_S: f64 = 300.0;

/// Capped exponential backoff with a floor, as in the reference.
#[derive(Debug, Default)]
pub struct Backoff {
    failures: u32,
    floor: f64,
}

impl Backoff {
    /// The next delay (seconds), then advances the failure count.
    pub fn next_delay(&mut self) -> f64 {
        let delay =
            (BACKOFF_BASE_S * 2.0_f64.powi(self.failures.min(16) as i32)).min(BACKOFF_MAX_S);
        self.failures += 1;
        delay.max(self.floor)
    }

    /// Resets the backoff after a healthy session.
    pub fn reset(&mut self) {
        self.failures = 0;
        self.floor = 0.0;
    }

    pub(crate) fn set_floor(&mut self, floor: f64) {
        self.floor = floor;
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Connects one session for `config`, registers, serves it until it ends or
/// shutdown is requested, and returns how it ended. Used by the production loop
/// and, with a simulated-VM config, by the integration tests.
pub async fn run_one_session(state: &Arc<DaemonState>, config: SessionConfig) -> Outcome {
    serve_session(
        state,
        &mut false,
        config,
        #[cfg(feature = "live-video")]
        None,
    )
    .await
}

/// How a session that could not be set up ends.
fn connect_failed(state: &Arc<DaemonState>, error: LinkError) -> Outcome {
    match error {
        LinkError::UpgradeRejected(401) => {
            state.set_link_state(LinkState::AuthFailed, Some("VM rejected the token".into()));
            Outcome::AuthRejected
        }
        LinkError::UpgradeRejected(status) if status >= 500 => {
            // The gateway answered but the VM behind it did not (asleep, restarting): that
            // is Muse's side being away, not this device being refused.
            state.set_link_state(
                LinkState::Reconnecting,
                Some(format!("Muse is not answering (HTTP {status})")),
            );
            state
                .unanswered
                .store(true, std::sync::atomic::Ordering::Release);
            Outcome::Closed
        }
        LinkError::UpgradeRejected(status) => {
            state.set_link_state(
                LinkState::AuthFailed,
                Some(format!("VM refused: HTTP {status}")),
            );
            Outcome::Forbidden
        }
        e => {
            state.set_link_state(LinkState::Reconnecting, Some(e.to_string()));
            Outcome::Closed
        }
    }
}

/// `wake_vm` is set when the session could not be set up because the gateway could not reach
/// the VM (see [`wake::wake_wanted`]); it is left alone otherwise.
async fn serve_session(
    state: &Arc<DaemonState>,
    wake_vm: &mut bool,
    mut config: SessionConfig,
    #[cfg(feature = "live-video")] binding: Option<crate::call::rtc::Binding>,
) -> Outcome {
    config.device = state.device();
    // The shared command list also goes to Hermes. Only Muse has a device guide.
    if let Some(commands) = config.device.commands.as_object_mut() {
        commands.insert("device.guide".into(), serde_json::json!({
            "description": "Get a short Markdown guide to this handheld, its controls, exit and recovery.",
            "required": {},
            "optional": {}
        }));
    }
    config.invoke_slots = Some(state.invoke_slots.clone());
    config.register_device = true;
    // Kept so a call can open its own voice session to the same VM.
    let kept = config.clone();

    state.set_link_state(LinkState::Connecting, None);
    let runner = Arc::new(DaemonRunner::new(state.clone()));
    let session = match LinkSession::connect(config, runner).await {
        Ok(s) => s,
        Err(e) => {
            // Only a gateway that cannot reach the VM is worth a wake.
            *wake_vm = wake::wake_wanted(&e);
            return connect_failed(state, e);
        }
    };

    state.set_link(Some(crate::backend::Link::Muse(Box::new(
        crate::muse::Link::new(
            session.clone(),
            kept,
            state.started(),
            #[cfg(feature = "live-video")]
            binding,
        ),
    ))));
    state.set_link_state(LinkState::Registering, None);
    match session.wait_registered().await {
        Ok(()) => {
            state.set_link_state(LinkState::Online, None);
            state.send_owed_reply();
            let id_state = state.clone();
            tokio::spawn(async move { id_state.refresh_identity().await });
        }
        Err(e) => {
            state.set_link(None);
            state.set_link_state(LinkState::AuthFailed, Some(e.to_string()));
            return Outcome::Forbidden;
        }
    }

    // Keep the lookup inside this session. Closing it cancels a slow read
    // before a reconnect or a different profile can take its place.
    let serve = async {
        tokio::select! {
            o = session.wait_closed() => o,
            () = state.wait_shutdown() => {
                session.request_stop();
                session.wait_closed().await;
                Outcome::Stopped
            }
        }
    };
    tokio::pin!(serve);
    let outcome = tokio::select! {
        o = &mut serve => o,
        Some(name) = session.read_muse_name() => {
            state.set_muse_name(Some(name));
            serve.await
        }
    };
    state.set_muse_name(None);
    state.set_link(None);
    if outcome != Outcome::Stopped {
        state.set_link_state(LinkState::Offline, None);
    }
    outcome
}

/// Fixed text for a failed VM lookup. The error itself stays in the log: it can carry
/// API detail that must not reach the screen. The DNS wording is what the app looks for.
fn lookup_failure_text(e: &muse_link::error::ApiError) -> &'static str {
    let dns = matches!(e, muse_link::error::ApiError::Transport(m) if {
        let m = m.to_ascii_lowercase();
        m.contains("failed to lookup address information")
            || m.contains("name or service not known")
            || m.contains("temporary failure in name resolution")
    });
    if dns {
        "Name lookup failed: temporary failure in name resolution"
    } else {
        "Could not reach Muse"
    }
}

/// The production reconnect loop. Fetches VMs with the device token and keeps a
/// session to the default VM, rotating tokens and backing off on failure.
///
/// This path reaches the real Muse device API and VM; it is exercised on-device
/// by the lead, not by the host test suite.
pub async fn run(state: Arc<DaemonState>) {
    let mut backoff = Backoff::default();
    let mut token_rejected = false;
    let mut unsaved: Option<Unsaved> = None;
    let wakes = Arc::new(Mutex::new(WakeGate::new(api::wake_jitter)));
    loop {
        if is_shutdown(&state) {
            return;
        }
        let name = state.active();
        let profile = match state.profiles.profile(&name) {
            Ok(p) => p,
            Err(_) => {
                sleep_or_stop(&state, UNPAIRED_POLL_S).await;
                continue;
            }
        };
        match profile.hermes_pairing() {
            Ok(Some(pairing)) => {
                crate::hermes::serve(&state, &profile, pairing, &mut backoff).await;
                continue;
            }
            Ok(None) => {}
            Err(e) => {
                // Not "unpaired": a record that cannot be read may still be a pairing.
                log::warn!("could not read the Hermes pairing: {e}");
                state.set_link_state(LinkState::Offline, Some("pairing unreadable".into()));
                sleep_or_stop(&state, UNPAIRED_POLL_S).await;
                continue;
            }
        }
        let Some(pairing) = current_pairing(&profile, &mut unsaved) else {
            // Nothing paired: the holds of whoever was paired go with it.
            lock(&wakes).reset();
            state.set_link_state(LinkState::Unpaired, None);
            sleep_or_stop(&state, UNPAIRED_POLL_S).await;
            continue;
        };

        let pairing = match maybe_refresh(&state, &profile, pairing, false, &mut unsaved).await {
            Some(p) => p,
            None => {
                sleep_or_stop(&state, TOKEN_RETRY_S).await;
                continue;
            }
        };

        // Carry the pairing stamp through discovery. A replacement during a
        // network wait must never give the previous session a new owner.
        #[cfg(feature = "live-video")]
        let binding = crate::call::rtc::Binding::at(profile.dir().join("pairing.json"));
        let (api_root, noise_host) = servers(&pairing);
        let access = pairing.access_token.expose().to_owned();
        let vms = match api::fetch_vms(&access, &api_root).await {
            Ok(v) => v,
            Err(e) if e.is_unauthorized() => {
                log::warn!("device token rejected by the API; refreshing");
                if maybe_refresh(&state, &profile, pairing.clone(), true, &mut unsaved)
                    .await
                    .is_none()
                {
                    sleep_or_stop(&state, TOKEN_RETRY_S).await;
                } else if token_rejected {
                    backoff.set_floor(AUTH_BACKOFF_MIN_S);
                    let d = backoff.next_delay();
                    sleep_or_stop(&state, d).await;
                }
                token_rejected = true;
                continue;
            }
            Err(e) => {
                let d = backoff.next_delay();
                log::info!("VM lookup failed ({e}); retrying in {d:.0}s");
                state.set_link_state(
                    LinkState::Reconnecting,
                    Some(lookup_failure_text(&e).into()),
                );
                sleep_or_stop(&state, d).await;
                continue;
            }
        };
        token_rejected = false;
        let Some(vm) = vms.iter().find(|v| v.is_default).or_else(|| vms.first()) else {
            let d = backoff.next_delay();
            log::warn!("the account has no VM; retrying in {d:.0}s");
            sleep_or_stop(&state, d).await;
            continue;
        };
        state.set_vm(Some(vm.vm_name.clone()), token_age(&pairing));

        let config = SessionConfig::new(
            noise_host,
            if vm.vm_id.is_empty() {
                vm.vm_name.clone()
            } else {
                vm.vm_id.clone()
            },
            vm.vm_auth_token.clone(),
            state.device(),
        );
        let started = Instant::now();
        let mut wake_vm = false;
        let outcome = serve_session(
            &state,
            &mut wake_vm,
            config,
            #[cfg(feature = "live-video")]
            binding,
        )
        .await;
        let lasted = started.elapsed().as_secs_f64();

        match outcome {
            Outcome::Stopped => return,
            Outcome::Unpaired => {
                let _ = profile.delete_pairing();
                state.pairing_changed();
                lock(&wakes).reset();
                state.set_link_state(LinkState::Unpaired, None);
                continue;
            }
            _ => {}
        }
        if wake_vm {
            // Without waiting for the answer: the reconnect's backoff runs meanwhile.
            if let Some(vm_id) = api::wake_vm_id(vm) {
                start_wake(&state, &wakes, &profile, &pairing, &api_root, vm_id);
            }
        }
        let healthy = lasted >= HEALTHY_SESSION_S;
        if healthy {
            backoff.reset();
        }
        if matches!(outcome, Outcome::AuthRejected | Outcome::Forbidden) {
            backoff.set_floor(AUTH_BACKOFF_MIN_S);
        }
        let delay = if healthy && outcome == Outcome::Closed {
            HEALTHY_RECONNECT_S
        } else {
            backoff.next_delay()
        };
        // A VM that is asleep comes back when its owner next talks to it from anywhere, and
        // tells them this device is offline until it has reconnected: keep the wait short.
        let delay = if state
            .unanswered
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            delay.min(UNANSWERED_RETRY_S)
        } else {
            delay
        };
        log::info!("reconnecting in {delay:.0}s");
        sleep_or_stop(&state, delay).await;
    }
}

fn lock(wakes: &Mutex<WakeGate>) -> MutexGuard<'_, WakeGate> {
    wakes.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Clears the gate's in-flight mark however the wake task ends, even when it is dropped
/// before it runs.
struct WakeEnd(Arc<Mutex<WakeGate>>);

impl Drop for WakeEnd {
    fn drop(&mut self) {
        lock(&self.0).finish();
    }
}

/// Asks the Muse API to wake `vm_id`, the VM the gateway could not reach, if the throttle
/// allows. The request runs on its own task so the reconnect is not held up by it.
fn start_wake(
    state: &Arc<DaemonState>,
    wakes: &Arc<Mutex<WakeGate>>,
    profile: &Profile,
    pairing: &Pairing,
    api_root: &str,
    vm_id: String,
) {
    let owner = wake::pairing_owner(profile.name(), pairing, api_root);
    if !lock(wakes).begin(&owner, &vm_id, Instant::now()) {
        return;
    }
    let end = WakeEnd(wakes.clone());
    let state = state.clone();
    let profile = profile.clone();
    // The token the lookup has just been given: the current one, rotated or not.
    let access = pairing.access_token.expose().to_owned();
    let snapshot = (pairing.access_token.clone(), pairing.refresh_token.clone());
    let api_root = api_root.to_owned();
    tokio::spawn(async move {
        let end = end;
        // The last checks before sending: never for a pairing that is not, as stored, the
        // one these tokens came from, nor once the daemon is stopping.
        if !stored_tokens_match(&profile, &snapshot.0, &snapshot.1) || is_shutdown(&state) {
            return;
        }
        let answer = tokio::select! {
            a = api::wake_vm(&access, &vm_id, &api_root) => a,
            () = state.wait_shutdown() => return,
        };
        let verdict = lock(&end.0).record(&owner, &vm_id, answer, Instant::now());
        // Nothing here names a token, a VM or an account.
        match verdict {
            Some(Verdict::Limited(wait)) => log::warn!(
                "the Muse API limited VM wakes; the next in {} s or later",
                wait.as_secs()
            ),
            Some(Verdict::Missing { first: true }) => log::warn!(
                "the Muse API has no wake for this device's Muse (HTTP 404); opening the Muse app wakes it"
            ),
            Some(Verdict::Refused {
                status,
                first: true,
            }) => log::warn!(
                "the Muse API didn't let this device wake its Muse (HTTP {status}); opening the Muse app wakes it"
            ),
            Some(Verdict::Answered(Some(status))) => {
                log::info!("asked the Muse API to wake the VM: HTTP {status}");
            }
            _ => {}
        }
    });
}

/// Whether the pairing stored now holds exactly these tokens. The optional wake is skipped
/// when it is unreadable, missing, replaced, or rotated (also when the rotation is not
/// saved yet, so the stored tokens are the older ones): the account name cannot prove it.
/// Compared in memory; nothing here is logged.
fn stored_tokens_match(profile: &Profile, access: &Secret, refresh: &Secret) -> bool {
    match profile.pairing() {
        Ok(Some(p)) => {
            p.access_token.expose() == access.expose()
                && p.refresh_token.expose() == refresh.expose()
        }
        _ => false,
    }
}

fn token_age(pairing: &Pairing) -> Option<u64> {
    (pairing.access_token_saved_at > 0)
        .then(|| now_unix().saturating_sub(pairing.access_token_saved_at))
}

/// Tokens the API rotated that could not be saved. The refresh token they replaced is
/// already retired, so until they are saved these are the only ones that work.
struct Unsaved {
    /// The profile they belong to.
    profile: String,
    /// The stored refresh token they replace.
    replaced: Secret,
    pairing: Pairing,
}

/// The pairing to use now: the stored one, or tokens that could not be saved yet in place
/// of the stored ones they replaced (and another try at saving them). A pairing changed
/// since, unpaired or paired again, wins over them.
fn current_pairing(profile: &Profile, unsaved: &mut Option<Unsaved>) -> Option<Pairing> {
    let stored = profile.pairing();
    // Another profile's tokens wait for that profile.
    let Some(waiting) = unsaved.take_if(|u| u.profile == profile.name()) else {
        return stored.ok().flatten();
    };
    let stored = match stored {
        // A card that will not write may not read either: that is no reason to drop them.
        Err(e) => {
            log::warn!("could not read the pairing ({e}); using the unsaved device token");
            None
        }
        // Unpaired since: they belong to a pairing that is gone.
        Ok(None) => return None,
        Ok(Some(p)) => Some(p),
    };
    if let Some(stored) = stored.filter(|s| s.refresh_token != waiting.replaced) {
        // Paired again since: the new pairing wins.
        return Some(stored);
    }
    match profile.save_pairing(&waiting.pairing) {
        Ok(()) => log::info!("rotated device token saved"),
        Err(e) => {
            log::warn!("still could not save the rotated device token: {e}");
            *unsaved = Some(Unsaved {
                profile: waiting.profile,
                replaced: waiting.replaced,
                pairing: waiting.pairing.clone(),
            });
        }
    }
    Some(waiting.pairing)
}

/// Saves tokens the API has just rotated, or keeps them in `unsaved` when they cannot be
/// saved: never falls back to the refresh token the API has retired.
fn rotated(
    profile: &Profile,
    pairing: &Pairing,
    access: String,
    refresh: String,
    now: u64,
    unsaved: &mut Option<Unsaved>,
) -> Pairing {
    match profile.rotate_tokens(
        Secret::new(access.clone()),
        Secret::new(refresh.clone()),
        now,
    ) {
        Ok(p) => {
            log::info!("device token rotated");
            *unsaved = None;
            p
        }
        Err(e) => {
            log::warn!("could not save the rotated device token ({e}); using it unsaved");
            let mut p = pairing.clone();
            p.access_token = Secret::new(access);
            p.refresh_token = Secret::new(refresh);
            p.access_token_saved_at = now;
            // What is stored is still what an earlier unsaved rotation replaced, if any.
            let replaced = unsaved
                .take_if(|u| u.profile == profile.name())
                .map_or_else(|| pairing.refresh_token.clone(), |u| u.replaced);
            *unsaved = Some(Unsaved {
                profile: profile.name().to_owned(),
                replaced,
                pairing: p.clone(),
            });
            p
        }
    }
}

async fn maybe_refresh(
    state: &Arc<DaemonState>,
    profile: &Profile,
    pairing: Pairing,
    force: bool,
    unsaved: &mut Option<Unsaved>,
) -> Option<Pairing> {
    if !force && pairing.access_token_saved_at > now_unix().saturating_sub(TOKEN_REFRESH_AGE_S) {
        return Some(pairing);
    }
    let identity = profile.identity().ok()?;
    let (api_root, _) = servers(&pairing);
    let sdk_token = profile.sdk_token().ok().flatten();
    let sdk = sdk_token.as_ref().map(|t| t.expose());
    match api::refresh_device_token(
        pairing.refresh_token.expose(),
        &identity.node_id(),
        &api_root,
        sdk,
    )
    .await
    {
        Ok(tokens) => Some(rotated(
            profile,
            &pairing,
            tokens.access_token,
            tokens.refresh_token,
            now_unix(),
            unsaved,
        )),
        Err(e) if e.is_unauthorized() => {
            let _ = profile.delete_pairing();
            state.pairing_changed();
            state.set_link_state(LinkState::Unpaired, Some("pairing revoked".into()));
            None
        }
        // Transient: keep using the current token unless this was a forced retry.
        Err(_) => {
            if force {
                None
            } else {
                Some(pairing)
            }
        }
    }
}

fn is_shutdown(state: &Arc<DaemonState>) -> bool {
    state.is_shutdown()
}

pub(crate) async fn sleep_or_stop(state: &Arc<DaemonState>, seconds: f64) {
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs_f64(seconds.max(0.0))) => {}
        () = state.wait_shutdown() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_server_that_is_not_muses_is_not_used() {
        use goblin_store::profiles::{Pairing, Secret};
        let mut pairing = Pairing::new(Secret::new("a"), Secret::new("r"), 0);
        let muse = (
            "https://api.muse.ai".to_owned(),
            "hatch.metaaivm.com".to_owned(),
        );
        // Nothing saved is the default.
        assert_eq!(servers(&pairing), muse);
        pairing.api_url_v2 = Some("https://api.muse.ai".into());
        pairing.noise_host = Some("hatch.metaaivm.com".into());
        assert_eq!(servers(&pairing), muse);
        // Each is judged by itself, and the tokens go to Muse or nowhere.
        pairing.api_url_v2 = Some("https://api.muse.ai.evil.example".into());
        assert_eq!(servers(&pairing), muse);
        pairing.api_url_v2 = None;
        pairing.noise_host = Some("evil.example".into());
        assert_eq!(servers(&pairing), muse);
    }

    #[test]
    fn lookup_failures_show_fixed_text_never_the_raw_error() {
        use muse_link::ApiError;
        let dns = lookup_failure_text(&ApiError::Transport(
            "error sending request for url (https://api.muse.ai/x?t=SECRET): failed to lookup address information: Name or service not known".into(),
        ));
        assert!(dns
            .to_ascii_lowercase()
            .contains("temporary failure in name resolution"));
        assert!(!dns.contains("SECRET") && !dns.contains("muse.ai"));
        for e in [
            ApiError::Transport("connection refused SECRET".into()),
            ApiError::Http(503),
            ApiError::BadResponse,
            ApiError::Request("SECRET".into()),
        ] {
            let t = lookup_failure_text(&e);
            assert_eq!(t, "Could not reach Muse");
        }
    }

    #[test]
    fn backoff_grows_then_caps_and_resets() {
        let mut b = Backoff::default();
        assert_eq!(b.next_delay(), 2.0);
        assert_eq!(b.next_delay(), 4.0);
        assert_eq!(b.next_delay(), 8.0);
        for _ in 0..10 {
            b.next_delay();
        }
        assert_eq!(b.next_delay(), 60.0);
        b.reset();
        assert_eq!(b.next_delay(), 2.0);
    }

    #[test]
    fn rotated_tokens_that_cannot_be_saved_are_used_until_they_are() {
        use goblin_store::{Layout, ProfileStore};
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = ProfileStore::open(Layout::new(dir.path().join("data"))).unwrap();
        let profile = store.create("work").unwrap();
        let mut stored = Pairing::from_value(&serde_json::json!({
            "access_token": "old-access", "refresh_token": "old-refresh",
            "access_token_saved_at": 1
        }))
        .unwrap();
        stored.access_token_saved_at = 1;
        profile.save_pairing(&stored).unwrap();

        // The card will not take a write: the new tokens are used, not the retired ones.
        let mode = |m| std::fs::set_permissions(profile.dir(), std::fs::Permissions::from_mode(m));
        mode(0o500).unwrap();
        let mut unsaved = None;
        let p = rotated(
            &profile,
            &stored,
            "a1".into(),
            "r1".into(),
            10,
            &mut unsaved,
        );
        assert_eq!(p.refresh_token.expose(), "r1");
        let now = current_pairing(&profile, &mut unsaved).unwrap();
        assert_eq!(now.refresh_token.expose(), "r1");
        // Rotated again before it could be saved: still replaces what is stored.
        rotated(&profile, &now, "a2".into(), "r2".into(), 20, &mut unsaved);
        assert_eq!(unsaved.as_ref().unwrap().replaced.expose(), "old-refresh");

        // Once it can, it is saved and nothing waits any more.
        mode(0o700).unwrap();
        let now = current_pairing(&profile, &mut unsaved).unwrap();
        assert_eq!(now.refresh_token.expose(), "r2");
        assert!(unsaved.is_none());
        let on_card = profile.pairing().unwrap().unwrap();
        assert_eq!(on_card.refresh_token.expose(), "r2");
        assert_eq!(on_card.access_token.expose(), "a2");
    }

    #[test]
    fn unsaved_tokens_give_way_to_a_pairing_changed_since() {
        use goblin_store::{Layout, ProfileStore};
        let dir = tempfile::tempdir().unwrap();
        let store = ProfileStore::open(Layout::new(dir.path().join("data"))).unwrap();
        let profile = store.create("work").unwrap();
        let fresh = Pairing::from_value(&serde_json::json!({
            "access_token": "new-access", "refresh_token": "paired-again"
        }))
        .unwrap();
        profile.save_pairing(&fresh).unwrap();
        let mut unsaved = Some(Unsaved {
            profile: "work".into(),
            replaced: Secret::new("old-refresh"),
            pairing: fresh.clone(),
        });
        unsaved.as_mut().unwrap().pairing.refresh_token = Secret::new("r1");
        let now = current_pairing(&profile, &mut unsaved).unwrap();
        assert_eq!(now.refresh_token.expose(), "paired-again");
        assert!(unsaved.is_none());
        profile.delete_pairing().unwrap();
        unsaved = Some(Unsaved {
            profile: "work".into(),
            replaced: Secret::new("paired-again"),
            pairing: fresh,
        });
        assert!(
            current_pairing(&profile, &mut unsaved).is_none(),
            "unpaired since"
        );
    }

    #[test]
    fn unsaved_tokens_wait_for_their_profile_and_survive_a_failed_read() {
        use goblin_store::{Layout, ProfileStore};
        let dir = tempfile::tempdir().unwrap();
        let store = ProfileStore::open(Layout::new(dir.path().join("data"))).unwrap();
        let work = store.create("work").unwrap();
        let other = store.create("other").unwrap();
        let old = Pairing::from_value(&serde_json::json!({
            "access_token": "old-access", "refresh_token": "old-refresh"
        }))
        .unwrap();
        work.save_pairing(&old).unwrap();
        let mut new = old.clone();
        new.refresh_token = Secret::new("r1");
        let mut unsaved = Some(Unsaved {
            profile: "work".into(),
            replaced: Secret::new("old-refresh"),
            pairing: new,
        });
        // Another profile, unpaired: nothing for it, and work's tokens still wait.
        assert!(current_pairing(&other, &mut unsaved).is_none());
        assert!(unsaved.is_some());
        // The pairing cannot be read: the waiting tokens are used, not dropped.
        std::fs::write(work.dir().join("pairing.json"), b"{not json").unwrap();
        let now = current_pairing(&work, &mut unsaved).unwrap();
        assert_eq!(now.refresh_token.expose(), "r1");
    }

    #[test]
    fn the_wake_guard_needs_the_stored_tokens_to_be_the_ones_it_was_given() {
        use goblin_store::{Layout, ProfileStore};
        let dir = tempfile::tempdir().unwrap();
        let store = ProfileStore::open(Layout::new(dir.path().join("data"))).unwrap();
        let profile = store.create("work").unwrap();
        let mk = |a: &str, r: &str, user: Option<&str>| {
            let mut p = Pairing::new(Secret::new(a), Secret::new(r), 0);
            p.username = user.map(str::to_owned);
            p
        };
        let ours = mk("a1", "r1", Some("alice"));
        let (a, r) = (ours.access_token.clone(), ours.refresh_token.clone());
        // Missing.
        assert!(!stored_tokens_match(&profile, &a, &r));
        // Same tokens: go, with or without a name.
        profile.save_pairing(&ours).unwrap();
        assert!(stored_tokens_match(&profile, &a, &r));
        profile.save_pairing(&mk("a1", "r1", None)).unwrap();
        assert!(stored_tokens_match(&profile, &a, &r));
        // Replaced credentials, whatever the name (same, or none).
        for user in [Some("alice"), None] {
            profile.save_pairing(&mk("a2", "r2", user)).unwrap();
            assert!(!stored_tokens_match(&profile, &a, &r), "{user:?}");
        }
        // Either token alone changed (a rotation, or one saved late).
        profile
            .save_pairing(&mk("a1", "r2", Some("alice")))
            .unwrap();
        assert!(!stored_tokens_match(&profile, &a, &r));
        profile
            .save_pairing(&mk("a2", "r1", Some("alice")))
            .unwrap();
        assert!(!stored_tokens_match(&profile, &a, &r));
        // Unreadable.
        std::fs::write(profile.dir().join("pairing.json"), b"{not json").unwrap();
        assert!(!stored_tokens_match(&profile, &a, &r));
        // Unpaired.
        profile.delete_pairing().unwrap();
        assert!(!stored_tokens_match(&profile, &a, &r));
    }

    #[test]
    fn backoff_floor_applies() {
        let mut b = Backoff::default();
        b.set_floor(15.0);
        assert_eq!(b.next_delay(), 15.0); // 2.0 raised to the floor
    }
}
