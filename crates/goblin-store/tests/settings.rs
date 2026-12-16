use std::sync::{Arc, Mutex};

use goblin_store::settings::*;
use goblin_store::StoreError;
use serde_json::{json, Map, Value};

fn map(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

#[test]
fn defaults_cover_every_documented_key() {
    let t = tempfile::tempdir().unwrap();
    let s = SettingsStore::open(&t.path().join("settings.json")).unwrap();
    let all = s.get(None).unwrap();
    let mut keys: Vec<&str> = all.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut expected = Settings::KEYS.to_vec();
    expected.sort_unstable();
    assert_eq!(keys, expected);
    assert_eq!(all["appearance.mode"], "system");
    assert_eq!(all["voice.speak_replies"], "never");
    assert_eq!(all["leds.mode"], "presence");
    assert_eq!(all["haptics.enabled"], true);
    assert!(!s.recovered());
}

#[test]
fn every_allowed_enum_value_is_accepted_and_others_rejected() {
    let cases: &[(&str, &[&str])] = &[
        ("appearance.mode", &["system", "light", "dark"]),
        (
            "appearance.chat_theme",
            &[
                "avatar",
                "default",
                "monochrome",
                "beige",
                "blue",
                "purple",
                "pink",
                "orange",
                "green",
            ],
        ),
        (
            "appearance.avatar_size",
            &["small", "medium", "large", "xl", "hidden"],
        ),
        ("voice.speak_replies", &["voice_only", "never"]),
        ("leds.mode", &["off", "presence", "presence_dim"]),
    ];
    for (key, values) in cases {
        for v in *values {
            let mut s = Settings::default();
            s.set_key(key, &json!(v))
                .unwrap_or_else(|e| panic!("{key}={v}: {e}"));
            assert_eq!(s.to_map()[*key], json!(v));
        }
        let mut s = Settings::default();
        assert!(matches!(
            s.set_key(key, &json!("bogus")),
            Err(StoreError::InvalidSetting { .. })
        ));
        assert!(s.set_key(key, &json!(3)).is_err());
    }
}

#[test]
fn switches_take_only_true_or_false() {
    let mut s = Settings::default();
    assert!(s.set_key("haptics.enabled", &json!(false)).is_ok());
    assert!(s.set_key("haptics.enabled", &json!("yes")).is_err());
    assert!(s.set_key("haptics.enabled", &json!(1)).is_err());
    assert!(s.set_key("haptics.enabled", &Value::Null).is_err());
    assert!(matches!(
        s.set_key("nope.key", &json!(1)),
        Err(StoreError::UnknownSetting(_))
    ));
    // A rejected value leaves the previous one in place.
    assert!(!s.haptics);
}

#[test]
fn set_is_atomic_persistent_and_notifies_only_real_changes() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("settings.json");
    let mut s = SettingsStore::open(&path).unwrap();
    let seen = Arc::new(Mutex::new(Vec::<Map<String, Value>>::new()));
    let sink = seen.clone();
    s.on_change(move |c| sink.lock().unwrap().push(c.clone()));

    let changed = s
        .set(&map(
            json!({"appearance.mode": "dark", "haptics.enabled": true}),
        ))
        .unwrap();
    assert_eq!(
        changed,
        map(json!({"appearance.mode": "dark"})),
        "vibration was already on"
    );
    assert_eq!(seen.lock().unwrap().len(), 1);

    // Same values again: no write, no notification.
    assert!(s
        .set(&map(json!({"appearance.mode": "dark"})))
        .unwrap()
        .is_empty());
    assert_eq!(seen.lock().unwrap().len(), 1);

    // One bad key rejects the whole request.
    let err = s.set(&map(
        json!({"appearance.mode": "light", "leds.mode": "disco"}),
    ));
    assert!(err.is_err());
    assert_eq!(s.settings().appearance_mode, AppearanceMode::Dark);
    assert_eq!(seen.lock().unwrap().len(), 1);

    drop(s);
    let reopened = SettingsStore::open(&path).unwrap();
    assert_eq!(reopened.settings().appearance_mode, AppearanceMode::Dark);
    let got = reopened.get(Some(&["appearance.mode".to_owned()])).unwrap();
    assert_eq!(got, map(json!({"appearance.mode": "dark"})));
    assert!(reopened.get(Some(&["zzz".to_owned()])).is_err());
}

#[test]
fn loading_tolerates_unknown_keys_bad_values_and_corruption() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("settings.json");
    std::fs::write(
        &path,
        r#"{"appearance.mode": "dark", "leds.mode": "disco", "future.key": 1, "haptics.enabled": 300}"#,
    )
    .unwrap();
    let s = SettingsStore::open(&path).unwrap();
    assert_eq!(s.settings().appearance_mode, AppearanceMode::Dark);
    assert_eq!(
        s.settings().leds_mode,
        LedMode::Presence,
        "bad value -> default"
    );
    assert!(s.settings().haptics, "bad value -> default");
    assert!(!s.recovered());

    std::fs::write(&path, "{ not json").unwrap();
    let s = SettingsStore::open(&path).unwrap();
    assert!(s.recovered());
    assert_eq!(*s.settings(), Settings::default());
    assert!(t.path().join("settings.json.corrupt").exists());
}

#[test]
fn legacy_always_speaks_only_voice_replies_and_saves_the_current_value() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("settings.json");
    std::fs::write(
        &path,
        json!({
            "voice.speak_replies": "always", "appearance.mode": "dark"
        })
        .to_string(),
    )
    .unwrap();
    let mut store = SettingsStore::open(&path).unwrap();
    assert!(!store.recovered());
    assert_eq!(store.settings().speak_replies, SpeakReplies::VoiceOnly);
    assert_eq!(
        store.get(None).unwrap()["voice.speak_replies"],
        "voice_only"
    );
    assert_eq!(store.settings().appearance_mode, AppearanceMode::Dark);
    store.set(&map(json!({"haptics.enabled": false}))).unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["voice.speak_replies"], "voice_only");
    assert_eq!(
        SettingsStore::open(&path).unwrap().settings().speak_replies,
        SpeakReplies::VoiceOnly
    );

    // Older local clients can still send the old spelling, but only get the current value back.
    let mut settings = Settings::default();
    settings
        .set_key("voice.speak_replies", &json!("always"))
        .unwrap();
    assert_eq!(settings.to_map()["voice.speak_replies"], "voice_only");
}

#[test]
fn each_profile_keeps_its_own_show_steps_and_the_device_its_own_settings() {
    let t = tempfile::tempdir().unwrap();
    let device = t.path().join("settings.json");
    let (a, b) = (t.path().join("a.json"), t.path().join("b.json"));
    let open = |profile: &std::path::Path| {
        SettingsStore::open(&device)
            .unwrap()
            .with_profile(profile)
            .unwrap()
    };
    let mut first = open(&a);
    // On by default, and listed with the device's own.
    assert_eq!(first.get(None).unwrap()["hermes.show_steps"], true);
    assert!(SettingsStore::is_profile_key("hermes.show_steps"));
    assert!(!SettingsStore::is_profile_key("appearance.mode"));
    let changed = first
        .set(&map(
            json!({"hermes.show_steps": false, "appearance.mode": "dark"}),
        ))
        .unwrap();
    assert_eq!(
        changed,
        map(json!({"hermes.show_steps": false, "appearance.mode": "dark"}))
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(&a).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"hermes.show_steps": false, "hermes.pinned": null})
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(&device).unwrap()).unwrap();
    assert!(saved.get("hermes.show_steps").is_none(), "not the device's");
    assert!(first.set(&map(json!({"hermes.show_steps": "no"}))).is_err());
    drop(first);

    // Another profile has its own, and the device's settings are shared.
    let second = open(&b);
    let all = second.get(None).unwrap();
    assert_eq!(all["hermes.show_steps"], true);
    assert_eq!(all["appearance.mode"], "dark");
    assert_eq!(open(&a).get(None).unwrap()["hermes.show_steps"], false);

    // Without a profile, the key is not known.
    let mut alone = SettingsStore::open(&device).unwrap();
    assert!(alone.get(None).unwrap().get("hermes.show_steps").is_none());
    assert!(matches!(
        alone.set(&map(json!({"hermes.show_steps": false}))),
        Err(StoreError::UnknownSetting(_))
    ));
}

/// What is pinned is each profile's own and kept in order. Emptying it is kept too, apart
/// from never having changed it; anything that is not a list of command names is refused.
#[test]
fn each_profile_keeps_what_it_pinned() {
    let t = tempfile::tempdir().unwrap();
    let device = t.path().join("settings.json");
    let (a, b) = (t.path().join("a.json"), t.path().join("b.json"));
    let open = |profile: &std::path::Path| {
        SettingsStore::open(&device)
            .unwrap()
            .with_profile(profile)
            .unwrap()
    };
    let pinned = |s: &SettingsStore| s.get(None).unwrap()["hermes.pinned"].clone();
    let mut first = open(&a);
    assert_eq!(pinned(&first), Value::Null);
    for names in [json!(["usage", "pdf", "a_b-2"]), json!([])] {
        first.set(&map(json!({"hermes.pinned": names}))).unwrap();
        assert_eq!(pinned(&open(&a)), names, "kept for the next start");
    }
    assert_eq!(pinned(&open(&b)), Value::Null, "not another profile's");

    let many = |n: usize| -> Vec<String> { (0..n).map(|i| format!("c{i}")).collect() };
    first
        .set(&map(json!({"hermes.pinned": many(300)})))
        .unwrap();
    for bad in [
        json!("usage"),
        json!([1]),
        json!([""]),
        json!(["/usage"]),
        json!(["Usage"]),
        json!(["a b"]),
        json!(["a".repeat(33)]),
        json!(["usage", "usage"]),
        json!(many(301)),
    ] {
        let set = first.set(&map(json!({"hermes.pinned": bad})));
        assert!(set.is_err(), "{bad}");
    }
    assert_eq!(pinned(&first), json!(many(300)), "what was kept stays");

    // A file with a bad list loses that list, not the rest of it.
    let file = json!({"hermes.show_steps": false, "hermes.pinned": ["No!"]});
    std::fs::write(&b, file.to_string()).unwrap();
    let second = open(&b);
    assert_eq!(pinned(&second), Value::Null);
    assert_eq!(second.get(None).unwrap()["hermes.show_steps"], false);
}

#[test]
fn live_video_is_explicit_and_per_profile() {
    let dir = tempfile::tempdir().unwrap();
    let open = |name: &str| {
        SettingsStore::open(&dir.path().join("device"))
            .unwrap()
            .with_profile(&dir.path().join(name))
            .unwrap()
    };
    let mut a = open("a");
    assert_eq!(a.get(None).unwrap()["voice.live_video"], false);
    assert!(a.set(&map(json!({"voice.live_video":"yes"}))).is_err());
    a.set(&map(json!({"hermes.pinned":["usage"]}))).unwrap();
    a.set(&map(json!({"voice.live_video":true}))).unwrap();
    assert_eq!(open("a").get(None).unwrap()["voice.live_video"], true);
    assert_eq!(open("b").get(None).unwrap()["voice.live_video"], false);
    a.set(&map(json!({"voice.live_video":false}))).unwrap();
    let saved = open("a").get(None).unwrap();
    assert_eq!(saved["voice.live_video"], false);
    assert_eq!(saved["hermes.pinned"], json!(["usage"]));
}
