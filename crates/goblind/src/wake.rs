//! When to ask the Muse API to wake a VM the gateway could not reach.
//!
//! A suspended VM answers the session's WebSocket upgrade with a gateway error (502, 503
//! or 504), and reconnecting alone never wakes it: only the owner's phone did. So the
//! reconnect loop asks `POST /vm/wake` too, without waiting for the answer. This module is
//! only the throttle, so that a VM that cannot be woken does not use up the owner's wake
//! budget: it holds no token and does no I/O, and takes the time as an argument.
//!
//! * One wake at most every [`WAKE_INTERVAL`] (plus jitter), for any VM, and one in flight.
//! * A VM the API refused (401, 403) or has no wake for (404) waits [`WAKE_REFUSED_INTERVAL`].
//! * A limit (429, or 503 with `Retry-After`) waits its `Retry-After`, else twice the last
//!   such wait, from [`WAKE_INTERVAL`] up to [`WAKE_LIMITED_MAX`].
//! * Holds belong to one pairing: another pairing, or another profile, starts afresh.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use goblin_store::profiles::Pairing;
use muse_link::{LinkError, WakeAnswer};

pub(crate) const WAKE_INTERVAL: Duration = Duration::from_secs(30);
pub(crate) const WAKE_REFUSED_INTERVAL: Duration = Duration::from_secs(600);
pub(crate) const WAKE_LIMITED_MAX: Duration = Duration::from_secs(3600);
/// Past this many VMs' holds, those that have ended make room (a pairing has few VMs).
pub(crate) const WAKE_HOLD_VMS: usize = 64;

/// Whether a session that failed to start is one a wake could help: the gateway answered the
/// upgrade but not for the VM behind it. Other refusals (401, 403, 500, 501), a failed
/// connection or a failed handshake are not a sleeping VM, and a wake would change nothing.
pub(crate) fn wake_wanted(error: &LinkError) -> bool {
    matches!(error, LinkError::UpgradeRejected(502..=504))
}

/// Who a wake hold belongs to: the profile and the account it is paired with, on the API
/// the tokens go to. Rotated tokens do not change it; pairing again as someone else, or
/// another profile, does. It holds no secret.
pub(crate) fn pairing_owner(profile: &str, pairing: &Pairing, api_root: &str) -> String {
    format!(
        "{profile}\u{1f}{}\u{1f}{api_root}",
        pairing.username.as_deref().unwrap_or("")
    )
}

#[derive(Default)]
struct Hold {
    until: Option<Instant>,
    /// The last limited wait, to double when the API sends no `Retry-After`.
    backoff: Duration,
    missing_logged: bool,
    refusal_logged: bool,
}

/// What an answer meant, for the log line the caller writes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Limited: the next wake of this VM waits this long (before jitter) or more.
    Limited(Duration),
    /// The API has no wake for this VM (404). `first`: the first time for it.
    Missing { first: bool },
    /// The API refused the device (401, 403). `first`: the first time for it.
    Refused { status: u16, first: bool },
    /// Any other answer, or none.
    Answered(Option<u16>),
}

pub(crate) struct WakeGate {
    owner: Option<String>,
    /// No wake of any VM before this.
    next: Option<Instant>,
    holds: HashMap<String, Hold>,
    in_flight: bool,
    jitter: fn() -> f64,
}

impl WakeGate {
    /// `jitter` gives a number in `[0, 1)`; every wait runs up to a quarter longer by it.
    pub(crate) fn new(jitter: fn() -> f64) -> Self {
        Self {
            owner: None,
            next: None,
            holds: HashMap::new(),
            in_flight: false,
            jitter,
        }
    }

    fn jittered(&self, wait: Duration) -> Duration {
        let j = (self.jitter)();
        let j = if j.is_finite() {
            j.clamp(0.0, 1.0)
        } else {
            0.0
        };
        wait + wait.mul_f64(0.25 * j)
    }

    /// Forgets the limits and holds of whoever they were, as when the pairing is gone.
    pub(crate) fn reset(&mut self) {
        self.owner = None;
        self.next = None;
        self.holds.clear();
    }

    /// Whether a wake of `vm_id` may go now for `owner`; if so, it is counted as started
    /// (and [`Self::finish`] must follow).
    pub(crate) fn begin(&mut self, owner: &str, vm_id: &str, now: Instant) -> bool {
        if self.owner.as_deref() != Some(owner) {
            self.reset();
            self.owner = Some(owner.to_owned());
        }
        if self.in_flight || self.due(vm_id).is_some_and(|due| now < due) {
            return false;
        }
        self.next = Some(now + self.jittered(WAKE_INTERVAL));
        self.in_flight = true;
        true
    }

    /// When the next wake of `vm_id` may go; `None`: at any time.
    fn due(&self, vm_id: &str) -> Option<Instant> {
        let hold = self.holds.get(vm_id).and_then(|h| h.until);
        match (self.next, hold) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// The wake has ended, answered or not.
    pub(crate) fn finish(&mut self) {
        self.in_flight = false;
    }

    fn hold(&mut self, vm_id: &str, now: Instant) -> &mut Hold {
        if !self.holds.contains_key(vm_id) && self.holds.len() >= WAKE_HOLD_VMS {
            // A hold that has not ended is never dropped for room.
            self.holds.retain(|_, h| h.until.is_some_and(|u| u > now));
        }
        self.holds.entry(vm_id.to_owned()).or_default()
    }

    /// Takes the API's answer for `vm_id`, if `owner` is still who the gate is for: an
    /// answer that lands after the pairing changed holds nothing off for the new one.
    pub(crate) fn record(
        &mut self,
        owner: &str,
        vm_id: &str,
        answer: WakeAnswer,
        now: Instant,
    ) -> Option<Verdict> {
        if self.owner.as_deref() != Some(owner) {
            return None;
        }
        let status = answer.status;
        // This answer decides the VM's next hold.
        self.hold(vm_id, now).until = None;
        if status == Some(429) || (status == Some(503) && answer.retry_after.is_some()) {
            let wait = Self::limited_wait(self.hold(vm_id, now), answer.retry_after);
            let until = now + self.jittered(wait);
            self.hold(vm_id, now).until = Some(until);
            return Some(Verdict::Limited(wait));
        }
        let refused = matches!(status, Some(401 | 403 | 404));
        if refused || status.is_some_and(|s| (200..300).contains(&s)) {
            // The API's word on the wake: any limit is over.
            self.hold(vm_id, now).backoff = Duration::ZERO;
        }
        if !refused {
            return Some(Verdict::Answered(status));
        }
        let until = now + self.jittered(WAKE_REFUSED_INTERVAL);
        let hold = self.hold(vm_id, now);
        hold.until = Some(until);
        let flag = if status == Some(404) {
            &mut hold.missing_logged
        } else {
            &mut hold.refusal_logged
        };
        let first = !std::mem::replace(flag, true);
        Some(match status {
            Some(404) => Verdict::Missing { first },
            s => Verdict::Refused {
                status: s.unwrap_or(0),
                first,
            },
        })
    }

    /// How long a limited wake holds the next off, before jitter: its `Retry-After`, at
    /// least [`WAKE_INTERVAL`] and at most [`WAKE_LIMITED_MAX`]; without one, twice the last
    /// such wait (the first: twice the floor).
    fn limited_wait(hold: &mut Hold, retry_after: Option<Duration>) -> Duration {
        if let Some(after) = retry_after {
            return after.clamp(WAKE_INTERVAL, WAKE_LIMITED_MAX);
        }
        let last = if hold.backoff.is_zero() {
            WAKE_INTERVAL
        } else {
            hold.backoff
        };
        hold.backoff = (last * 2).min(WAKE_LIMITED_MAX);
        hold.backoff
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }
    fn no_jitter() -> f64 {
        0.0
    }
    fn full_jitter() -> f64 {
        0.999_999
    }
    fn answer(status: u16) -> WakeAnswer {
        WakeAnswer {
            status: Some(status),
            retry_after: None,
        }
    }
    fn after(status: u16, secs: u64) -> WakeAnswer {
        WakeAnswer {
            status: Some(status),
            retry_after: Some(s(secs)),
        }
    }
    const A: &str = "work\u{1f}alice\u{1f}https://api.muse.ai";

    /// A gate that has just started and finished one wake of `vm` at `t0`.
    fn after_wake(gate: &mut WakeGate, vm: &str, t0: Instant, a: WakeAnswer) -> Option<Verdict> {
        assert!(gate.begin(A, vm, t0));
        gate.finish();
        gate.record(A, vm, a, t0)
    }

    #[test]
    fn only_the_gateway_errors_of_a_sleeping_vm_trigger_a_wake() {
        for status in [502, 503, 504] {
            assert!(wake_wanted(&LinkError::UpgradeRejected(status)), "{status}");
        }
        for status in [200, 400, 401, 403, 404, 429, 500, 501, 505] {
            assert!(
                !wake_wanted(&LinkError::UpgradeRejected(status)),
                "{status}"
            );
        }
        assert!(!wake_wanted(&LinkError::Connect("refused".into())));
        assert!(!wake_wanted(&LinkError::Timeout));
        assert!(!wake_wanted(&LinkError::NotConnected));
        assert!(!wake_wanted(&LinkError::SessionEnded));
    }

    #[test]
    fn a_first_wake_goes_and_at_most_one_is_in_flight() {
        let t0 = Instant::now();
        let mut g = WakeGate::new(no_jitter);
        assert!(g.begin(A, "vm1", t0));
        assert!(!g.begin(A, "vm1", t0 + s(3600)), "one at a time");
        assert!(!g.begin(A, "vm2", t0 + s(3600)), "whichever VM");
        g.finish();
        assert!(g.begin(A, "vm1", t0 + s(3600)));
    }

    #[test]
    fn wakes_are_spaced_by_the_interval_and_its_jitter_for_any_vm() {
        let t0 = Instant::now();
        let mut g = WakeGate::new(no_jitter);
        after_wake(&mut g, "vm1", t0, answer(200));
        assert!(!g.begin(A, "vm2", t0 + s(29)));
        assert!(g.begin(A, "vm2", t0 + s(30)));

        // Up to a quarter longer: 37.5 s, never more.
        let mut g = WakeGate::new(full_jitter);
        after_wake(&mut g, "vm1", t0, answer(200));
        assert!(!g.begin(A, "vm1", t0 + s(37)));
        assert!(g.begin(A, "vm1", t0 + s(38)));
    }

    #[test]
    fn a_bad_jitter_is_clamped() {
        let t0 = Instant::now();
        let mut g = WakeGate::new(|| f64::NAN);
        after_wake(&mut g, "vm", t0, answer(200));
        assert!(g.begin(A, "vm", t0 + s(30)));
        let mut g = WakeGate::new(|| 50.0);
        after_wake(&mut g, "vm", t0, answer(200));
        assert!(g.begin(A, "vm", t0 + s(38)));
    }

    #[test]
    fn a_refusal_or_a_missing_wake_holds_that_vm_off_for_ten_minutes() {
        let t0 = Instant::now();
        for status in [401, 403, 404] {
            let mut g = WakeGate::new(no_jitter);
            let v = after_wake(&mut g, "vm1", t0, answer(status)).unwrap();
            match status {
                404 => assert_eq!(v, Verdict::Missing { first: true }),
                _ => assert_eq!(
                    v,
                    Verdict::Refused {
                        status,
                        first: true
                    }
                ),
            }
            assert!(!g.begin(A, "vm1", t0 + s(599)), "{status}");
            assert!(
                g.begin(A, "vm2", t0 + s(30)),
                "another VM is not held: {status}"
            );
            g.finish();
            assert!(g.begin(A, "vm1", t0 + s(600)), "{status}");
        }
    }

    #[test]
    fn a_repeated_refusal_is_reported_as_not_first() {
        let t0 = Instant::now();
        let mut g = WakeGate::new(no_jitter);
        after_wake(&mut g, "vm1", t0, answer(404));
        let v = after_wake(&mut g, "vm1", t0 + s(600), answer(404)).unwrap();
        assert_eq!(v, Verdict::Missing { first: false });
        // Another kind of refusal has its own first time.
        let v = after_wake(&mut g, "vm1", t0 + s(1200), answer(403)).unwrap();
        assert_eq!(
            v,
            Verdict::Refused {
                status: 403,
                first: true
            }
        );
    }

    #[test]
    fn a_limit_waits_its_retry_after_within_bounds() {
        let t0 = Instant::now();
        for (hinted, waits) in [(90, 90), (1, 30), (0, 30), (86_400, 3600)] {
            for status in [429, 503] {
                let mut g = WakeGate::new(no_jitter);
                let v = after_wake(&mut g, "vm1", t0, after(status, hinted)).unwrap();
                assert_eq!(v, Verdict::Limited(s(waits)), "{status} {hinted}");
                assert!(!g.begin(A, "vm1", t0 + s(waits - 1)));
                assert!(g.begin(A, "vm1", t0 + s(waits)));
            }
        }
        // The jitter applies to the hint too.
        let mut g = WakeGate::new(full_jitter);
        after_wake(&mut g, "vm1", t0, after(429, 100));
        assert!(!g.begin(A, "vm1", t0 + s(124)));
        assert!(g.begin(A, "vm1", t0 + s(125)));
    }

    #[test]
    fn a_limit_without_retry_after_doubles_up_to_the_cap_and_recovers() {
        let t0 = Instant::now();
        let mut g = WakeGate::new(no_jitter);
        let mut now = t0;
        let mut seen = Vec::new();
        for _ in 0..9 {
            let v = after_wake(&mut g, "vm1", now, answer(429)).unwrap();
            let Verdict::Limited(w) = v else {
                panic!("{v:?}")
            };
            seen.push(w.as_secs());
            now += w;
        }
        assert_eq!(seen, [60, 120, 240, 480, 960, 1920, 3600, 3600, 3600]);
        // A 200 ends the limit: the next one starts again from the floor.
        let v = after_wake(&mut g, "vm1", now, answer(200)).unwrap();
        assert_eq!(v, Verdict::Answered(Some(200)));
        now += s(30);
        let v = after_wake(&mut g, "vm1", now, answer(429)).unwrap();
        assert_eq!(v, Verdict::Limited(s(60)));
    }

    #[test]
    fn a_503_without_retry_after_and_other_failures_only_keep_the_floor() {
        let t0 = Instant::now();
        for a in [
            answer(503),
            answer(502),
            answer(500),
            answer(400),
            WakeAnswer {
                status: None,
                retry_after: None,
            },
        ] {
            let mut g = WakeGate::new(no_jitter);
            let v = after_wake(&mut g, "vm1", t0, a).unwrap();
            assert_eq!(v, Verdict::Answered(a.status));
            assert!(!g.begin(A, "vm1", t0 + s(29)));
            assert!(g.begin(A, "vm1", t0 + s(30)), "{a:?}");
        }
    }

    #[test]
    fn a_failed_wake_does_not_end_a_limit() {
        let t0 = Instant::now();
        let mut g = WakeGate::new(no_jitter);
        after_wake(&mut g, "vm1", t0, answer(429)); // 60 s, backoff 60
        let now = t0 + s(60);
        // No answer says nothing: the next limit still doubles.
        after_wake(&mut g, "vm1", now, answer(502));
        let v = after_wake(&mut g, "vm1", now + s(30), answer(429)).unwrap();
        assert_eq!(v, Verdict::Limited(s(120)));
    }

    #[test]
    fn holds_are_per_vm() {
        let t0 = Instant::now();
        let mut g = WakeGate::new(no_jitter);
        after_wake(&mut g, "vm1", t0, after(429, 1800));
        assert!(g.begin(A, "vm2", t0 + s(30)));
        g.finish();
        g.record(A, "vm2", answer(200), t0 + s(30));
        assert!(!g.begin(A, "vm1", t0 + s(1799)));
        assert!(g.begin(A, "vm1", t0 + s(1800)));
    }

    #[test]
    fn another_pairing_or_profile_starts_afresh() {
        let t0 = Instant::now();
        let mut g = WakeGate::new(no_jitter);
        after_wake(&mut g, "vm1", t0, after(429, 3600));
        let bob = pairing_owner("work", &pairing("bob"), "https://api.muse.ai");
        let other = pairing_owner("play", &pairing("alice"), "https://api.muse.ai");
        let alice = pairing_owner("work", &pairing("alice"), "https://api.muse.ai");
        assert_eq!(alice, A);
        for owner in [&bob, &other] {
            assert!(g.begin(owner, "vm1", t0 + s(1)), "{owner:?}");
            g.finish();
            // Back to the first owner: that one is a new owner now, too.
            assert!(g.begin(A, "vm1", t0 + s(2)));
            g.finish();
        }
    }

    #[test]
    fn an_answer_for_a_replaced_pairing_holds_nothing_off_for_the_new_one() {
        let t0 = Instant::now();
        let mut g = WakeGate::new(no_jitter);
        assert!(g.begin(A, "vm1", t0));
        // The pairing is replaced while the wake is out.
        assert!(
            !g.begin("work\u{1f}bob\u{1f}x", "vm1", t0 + s(1)),
            "still in flight"
        );
        g.finish();
        assert_eq!(g.record(A, "vm1", after(429, 3600), t0 + s(2)), None);
        assert!(g.begin("work\u{1f}bob\u{1f}x", "vm1", t0 + s(40)));
        g.finish();
        assert_eq!(
            g.record("work\u{1f}carol\u{1f}x", "vm1", answer(404), t0),
            None
        );
        assert!(g.begin("work\u{1f}bob\u{1f}x", "vm1", t0 + s(80)));
    }

    #[test]
    fn reset_forgets_every_hold() {
        let t0 = Instant::now();
        let mut g = WakeGate::new(no_jitter);
        after_wake(&mut g, "vm1", t0, after(429, 3600));
        g.reset();
        assert!(g.begin(A, "vm1", t0 + s(1)));
    }

    #[test]
    fn holds_for_many_vms_stay_bounded_and_live_ones_stay() {
        let t0 = Instant::now();
        let mut g = WakeGate::new(no_jitter);
        let mut now = t0;
        for i in 0..200 {
            assert!(g.begin(A, &format!("vm{i}"), now), "{i}");
            g.finish();
            g.record(A, &format!("vm{i}"), answer(200), now);
            now += s(30);
        }
        assert!(g.holds.len() <= WAKE_HOLD_VMS, "{}", g.holds.len());
        // A hold still running when room is needed is kept.
        let mut g = WakeGate::new(no_jitter);
        after_wake(&mut g, "keep", t0, after(429, 3600));
        let mut now = t0 + s(30);
        for i in 0..100 {
            after_wake(&mut g, &format!("vm{i}"), now, answer(200));
            now += s(30);
        }
        assert!(g.holds.contains_key("keep"));
    }

    fn pairing(user: &str) -> Pairing {
        let mut p = Pairing::from_value(&serde_json::json!({
            "access_token": "synthetic-access", "refresh_token": "synthetic-refresh"
        }))
        .unwrap();
        p.username = Some(user.to_owned());
        p
    }

    #[test]
    fn the_owner_survives_a_token_rotation_and_holds_no_secret() {
        let mut p = pairing("alice");
        let before = pairing_owner("work", &p, "https://api.muse.ai");
        p.access_token = goblin_store::profiles::Secret::new("rotated-access");
        p.refresh_token = goblin_store::profiles::Secret::new("rotated-refresh");
        let after = pairing_owner("work", &p, "https://api.muse.ai");
        assert_eq!(before, after);
        assert!(!after.contains("synthetic") && !after.contains("rotated"));
        assert_ne!(
            before,
            pairing_owner("work", &p, "https://other.muse.ai"),
            "another API server"
        );
    }
}
