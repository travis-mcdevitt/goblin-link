use super::*;

#[test]
#[ignore = "needs a built UI, Python and SDL in target/live-sim/sdl"]
fn native_message_recovery() {
    assert!(std::process::Command::new("python3")
        .args(["-B", "../../tools/sim-message-recovery.py"])
        .status()
        .unwrap()
        .success());
}

fn chat(turns: Vec<Turn>) -> (App, Ui) {
    let mut mock = MockProvider::new();
    mock.chat = turns;
    mock.set_demo_quick_replies(vec![]);
    let mut app = App::with_provider(Theme::new(Mode::Light, 1.), Box::new(mock));
    let mut ui = Ui::new().unwrap();
    app.reduce_motion = true;
    app.show_chat();
    for _ in 0..3 {
        frame(&mut app, &mut ui, 100);
    }
    (app, ui)
}

fn press(app: &mut App, ui: &mut Ui, key: Button) {
    app.handle(
        InputEvent {
            button: key,
            phase: Phase::Press,
        },
        ui,
    );
}

#[test]
fn emptying_a_quote_releases_the_reply_unless_audio_is_attached() {
    for (method, audio) in [
        ("tap", false),
        ("hold", false),
        ("clear", false),
        ("clear", true),
    ] {
        let (mut app, mut ui) = chat(vec![]);
        app.messages.draft = Recipient::current(&*app.data);
        assert!(app.messages.has_draft());
        app.messages.audio = audio.then(|| "take".into());
        app.keyboard_open = true;
        app.composer = if method == "tap" {
            "x".into()
        } else {
            quote(&"é😀".repeat(160))
        };
        if method == "clear" {
            for key in [Button::Select, Button::L2, Button::L2] {
                press(&mut app, &mut ui, key);
            }
        } else {
            let count = app.composer.chars().count();
            press(&mut app, &mut ui, Button::X);
            for _ in 1..count {
                app.handle(
                    InputEvent {
                        button: Button::X,
                        phase: Phase::Repeat,
                    },
                    &mut ui,
                );
            }
        }
        assert!(app.composer.is_empty());
        assert_eq!(app.messages.has_draft(), audio, "{method}");
        assert_eq!(app.messages.audio.is_some(), audio);
    }
}

fn frame(app: &mut App, ui: &mut Ui, now: u64) {
    app.tick(ui, now);
    app.render(&mut Canvas::new(640, 480), ui, now);
}

fn focus(app: &mut App, ui: &mut Ui, button: Button) {
    press(app, ui, button);
    frame(app, ui, app.now_ms + 100);
    assert!(app.messages.focused().is_some());
    assert!(matches!(app.overlay, Overlay::None));
    assert!(ui.ring.target.is_none(), "no competing composer ring");
}

fn menu(app: &mut App, ui: &mut Ui, expected: Action) {
    press(app, ui, Button::A);
    assert!(matches!(app.overlay, Overlay::Messages));
    press(app, ui, Button::Start);
    assert!(!app.messages.menu.as_ref().unwrap().drawn);
    frame(app, ui, app.now_ms + 100);
    let menu = app.messages.menu.as_ref().unwrap();
    assert!(menu.drawn);
    assert_eq!(menu.action, expected);
}

fn failed(status: TurnStatus) -> Turn {
    Turn {
        status,
        ..Turn::user("send this text")
    }
}

#[test]
fn dpad_and_shoulders_move_in_chat_and_b_goes_to_newest() {
    let (mut app, mut ui) = chat(
        (0..60)
            .map(|i| Turn::agent(&format!("Message {i}")))
            .collect(),
    );
    let key = Screen::Chat.key();
    let newest = app.scroll_of(key);
    focus(&mut app, &mut ui, Button::Up);
    assert_eq!(app.messages.focused(), Some(59));
    focus(&mut app, &mut ui, Button::Up);
    assert_eq!(app.messages.focused(), Some(58));
    focus(&mut app, &mut ui, Button::L2);
    let index = app.messages.focused().unwrap();
    assert!(index < 57);
    assert!(app.scroll_of(key) < newest);
    focus(&mut app, &mut ui, Button::Down);
    assert_eq!(app.messages.focused(), Some(index + 1));
    focus(&mut app, &mut ui, Button::R2);
    assert!(app.messages.focused().unwrap() > index + 1);
    press(&mut app, &mut ui, Button::B);
    assert!(app.messages.focused().is_none());
    assert!((app.scroll_of(key) - newest).abs() < 0.5);
    focus(&mut app, &mut ui, Button::L2);
    assert!(app.messages.focused().unwrap() < 59);
    assert_eq!(app.data.main_chat().len(), 60);
}

#[test]
fn tall_message_pages_and_reply_quotes_only_the_displayed_bubble() {
    let long = format!("“Two”\n  lines\t{}", "green word\n\n".repeat(120));
    let (mut app, mut ui) = chat(vec![
        Turn::agent(&long),
        Turn::agent(""),
        Turn::user("last"),
    ]);
    focus(&mut app, &mut ui, Button::Up);
    press(&mut app, &mut ui, Button::Up);
    press(&mut app, &mut ui, Button::A);
    assert!(
        app.messages.menu.is_none(),
        "a new selection must be drawn first"
    );
    frame(&mut app, &mut ui, 500);
    let before = app.scroll_of(Screen::Chat.key());
    focus(&mut app, &mut ui, Button::L2);
    assert!(
        app.scroll_of(Screen::Chat.key()) < before,
        "before {before} span {:?}",
        app.messages.span(0)
    );
    assert_eq!(app.messages.focused(), Some(0));
    menu(&mut app, &mut ui, Action::Reply);
    press(&mut app, &mut ui, Button::A);
    press(&mut app, &mut ui, Button::A);
    assert!(!app.keyboard_open);
    assert!(app.composer.starts_with("“\"Two\" lines green"));
    assert!(app.composer.ends_with("…”\n"));
    assert!(app.composer.len() <= QUOTE_BYTES);
    assert!(quote(&"界".repeat(500)).len() <= QUOTE_BYTES);
    assert_eq!(app.data.main_chat()[0].body, long);
    assert_eq!(app.data.main_chat().len(), 3);
    frame(&mut app, &mut ui, 1400);
    press(&mut app, &mut ui, Button::A);
    assert!(!app.keyboard_open);
    press(&mut app, &mut ui, Button::Start);
    assert_eq!(app.data.main_chat().len(), 3);
    press(&mut app, &mut ui, Button::X);
    assert!(app.keyboard_open);
    press(&mut app, &mut ui, Button::A);
    press(&mut app, &mut ui, Button::B);
    assert!(!app.keyboard_open && app.messages.has_draft());
    let edited = app.composer.clone();
    press(&mut app, &mut ui, Button::Start);
    press(&mut app, &mut ui, Button::Start);
    assert_eq!(
        app.data
            .main_chat()
            .iter()
            .filter(|t| t.body == edited)
            .count(),
        1
    );
}

#[test]
fn explicit_resend_keeps_original_and_draft_even_on_double_tap() {
    for (status, action) in [
        (TurnStatus::Failed, Action::Resend),
        (TurnStatus::Unconfirmed, Action::ResendUncertain),
    ] {
        let mut text = failed(status);
        text.body = "long text ".repeat(300);
        let (mut app, mut ui) = chat(vec![text.clone()]);
        app.composer = "unrelated".into();
        focus(&mut app, &mut ui, Button::Up);
        press(&mut app, &mut ui, Button::Start);
        assert_eq!(app.data.main_chat().len(), 1);
        menu(&mut app, &mut ui, action);
        press(&mut app, &mut ui, Button::A);
        press(&mut app, &mut ui, Button::B);
        assert_eq!(app.data.main_chat().len(), 1);
        menu(&mut app, &mut ui, action);
        press(&mut app, &mut ui, Button::Start);
        press(&mut app, &mut ui, Button::Start);
        assert_eq!(app.data.main_chat().len(), 2);
        assert_eq!(app.data.main_chat()[0].status, status);
        assert_eq!(app.data.main_chat()[0].body, text.body);
        assert_eq!(app.data.main_chat()[1].body, text.body);
        assert_eq!(app.composer, "unrelated");
        assert!(app.messages.focused().is_none());
    }
}

#[test]
fn history_yields_to_talk_and_consent_and_never_overwrites_a_draft() {
    let (mut app, mut ui) = chat(vec![Turn::agent("a map")]);
    app.composer = "half written".into();
    focus(&mut app, &mut ui, Button::Up);
    press(&mut app, &mut ui, Button::A);
    assert!(app.messages.menu.is_none());
    assert_eq!(app.composer, "half written");
    press(&mut app, &mut ui, Button::R1);
    assert_eq!(app.talk_button, Some(Button::R1));
    press(&mut app, &mut ui, Button::B);
    assert_eq!(app.composer, "half written");
    let (mut app, mut ui) = chat(vec![failed(TurnStatus::Failed)]);
    focus(&mut app, &mut ui, Button::L2);
    menu(&mut app, &mut ui, Action::Resend);
    app.data.set_demo_scenario("request");
    let n = app.data.main_chat().len();
    press(&mut app, &mut ui, Button::Start);
    assert!(app.messages.focused().is_none());
    assert_eq!(app.data.main_chat().len(), n);
    assert!(app.data.demo_answers().is_empty());
}

#[test]
fn no_resend_or_edited_quote_crosses_chats_or_same_agent_profiles() {
    for profile in [true, false] {
        for resend in [true, false] {
            let t = if resend {
                failed(TurnStatus::Unconfirmed)
            } else {
                Turn::agent("private")
            };
            let (mut app, mut ui) = chat(vec![t]);
            focus(&mut app, &mut ui, Button::Up);
            if resend {
                menu(&mut app, &mut ui, Action::ResendUncertain);
            } else {
                menu(&mut app, &mut ui, Action::Reply);
                press(&mut app, &mut ui, Button::A);
                app.composer.push_str("more");
            }
            frame(&mut app, &mut ui, 1000);
            if profile {
                app.data.switch_profile("work").unwrap();
            } else {
                app.open_chat("side");
            }
            let count = app.data.main_chat().len();
            press(&mut app, &mut ui, Button::Start);
            assert!(app.composer.is_empty() && !app.keyboard_open);
            assert!(app.messages.menu.is_none());
            assert_eq!(app.data.main_chat().len(), count);
        }
    }
}

#[test]
fn the_closed_composer_draws_the_quote_above_the_reply() {
    let (mut app, mut ui) = chat(vec![Turn::agent("The city map")]);
    focus(&mut app, &mut ui, Button::Up);
    menu(&mut app, &mut ui, Action::Reply);
    press(&mut app, &mut ui, Button::A);
    frame(&mut app, &mut ui, 1000);
    assert!(!app.keyboard_open);
    assert_eq!(app.composer, "“The city map”\n");
    let mut c = Canvas::new(640, 480);
    app.render(&mut c, &mut ui, 1000);
    let before = c.pixels().to_vec();
    app.composer = "“”\n".into();
    app.render(&mut c, &mut ui, 1000);
    let top = app.messages.bottom as usize;
    let end = top + app.theme.metrics.row as usize;
    let changed = before
        .iter()
        .zip(c.pixels())
        .enumerate()
        .filter(|(i, (a, b))| (top..end).contains(&(i / 640)) && a != b)
        .count();
    assert!(changed > 50, "missing quote in the composer");
}

#[test]
fn focus_changes_only_the_bubble_edge_in_the_transcript() {
    for turn in [Turn::agent("An answer"), failed(TurnStatus::Unconfirmed)] {
        let (mut app, mut ui) = chat(vec![Turn::agent("First"), turn]);
        let mut c = Canvas::new(640, 480);
        app.render(&mut c, &mut ui, 100);
        let bubble = ui.last_bubble;
        let before = c.pixels().to_owned();
        press(&mut app, &mut ui, Button::Up);
        app.render(&mut c, &mut ui, 100);
        let edge = app.theme.metrics.focus.max(2.) + 2.;
        let outer = bubble.inflate(edge);
        let inner = bubble.inflate(-app.theme.metrics.radius_card);
        let mut count = 0;
        for (i, (a, b)) in before.iter().zip(c.pixels()).enumerate() {
            let (x, y) = ((i % 640) as f32, (i / 640) as f32);
            if a == b || y >= app.messages.bottom {
                continue;
            }
            let inside = |r: Rect| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
            assert!(
                inside(outer) && !inside(inner),
                "unexpected change at {x},{y}"
            );
            count += 1;
        }
        assert!(count > 100, "missing border");
    }
}

#[test]
fn a_cached_caption_above_many_attachments_scrolls_to_its_text() {
    let mut mixed = Turn::agent("The caption");
    mixed.media = (0..8)
        .map(|_| crate::media::Media {
            picture: None,
            video: None,
            is_video: false,
            label: "Tile".into(),
        })
        .collect();
    let mut turns = vec![mixed];
    turns.extend((0..15).map(|_| Turn::user("next")));
    let (mut app, mut ui) = chat(turns);
    focus(&mut app, &mut ui, Button::L1);
    for _ in 0..15 {
        focus(&mut app, &mut ui, Button::Up);
    }
    assert_eq!(app.messages.focused(), Some(0));
    assert_eq!(app.message_action(), Some(Action::Reply));
}
