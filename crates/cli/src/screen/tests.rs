use host::elements::{Entry, Found, Numbered, Rect, Screen, Target, Wait};
use host::{Button, Direction, ErrorCode};
use serde_json::json;

use super::*;

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_string).collect()
}

fn entry() -> Entry {
    Entry {
        application: "Editor".into(),
        role: "button".into(),
        name: Some("Save".into()),
        value: None,
        states: Vec::new(),
        frame: Some(Rect::new(640, 400, 80, 24)),
        key: Some("1.2".into()),
        identifier: Some("settings-save".into()),
        depth: 2,
        holder: None,
    }
}

#[test]
fn then_splits_a_command_line_into_steps() {
    let steps = split_chain(&words(
        "dev 12 --then type hello --then key Return --then look --changes",
    ));
    assert_eq!(
        steps,
        vec![
            words("dev 12"),
            words("type hello"),
            words("key Return"),
            words("look --changes")
        ]
    );
    // What follows -- is the step's own, a --then too: nothing is left to split.
    let steps = split_chain(&words("dev -- --then --then key Return"));
    assert_eq!(steps, vec![words("dev -- --then --then key Return")]);
    let steps = split_chain(&words("dev 1 --then type -- --then"));
    assert_eq!(steps, vec![words("dev 1"), words("type -- --then")]);
    assert_eq!(split_chain(&words("dev 1 2")), vec![words("dev 1 2")]);
}

#[test]
fn a_chain_has_one_machine_and_all_its_steps() {
    let (machine, steps) =
        parse_chain("click", &words("dev 12 --then type hello --then look --changes")).unwrap();
    assert_eq!(machine, "dev");
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[0].0, "click");
    assert_eq!(steps[1].0, "type");
    assert!(matches!(&steps[2].1, Step::Look { options, .. } if options.changes));
    // A step that can't be read stops everything before anything is done.
    for bad in [
        "dev 12 --then",
        "dev 12 --then nonsense",
        "dev 12 --then click",
        "--then look",
        "",
    ] {
        let error = parse_chain("click", &words(bad)).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{bad}");
    }
}

#[test]
fn click_takes_the_four_kinds_of_target() {
    let click = |text: &str| parse("click", &words(text)).unwrap();
    assert_eq!(
        click("12"),
        Step::Click {
            target: Target::Number(12),
            button: Button::Left,
            count: 1
        }
    );
    assert_eq!(
        click("#settings-save --right"),
        Step::Click {
            target: Target::Id("settings-save".into()),
            button: Button::Right,
            count: 1
        }
    );
    assert_eq!(
        click("Save --double"),
        Step::Click {
            target: Target::Text("Save".into()),
            button: Button::Left,
            count: 2
        }
    );
    assert_eq!(
        click("640 400 --count 3"),
        Step::Click {
            target: Target::Point(640.0, 400.0),
            button: Button::Left,
            count: 3
        }
    );
    assert!(parse("click", &[]).is_err());
    assert!(parse("click", &words("1 2 3")).is_err());
    assert!(parse("click", &words("1 --count 7")).is_err());
}

#[test]
fn drag_takes_targets_and_the_old_four_numbers() {
    assert_eq!(
        parse("drag", &words("Save --to 300 400")).unwrap(),
        Step::Drag {
            from: Target::Text("Save".into()),
            to: Target::Point(300.0, 400.0),
            button: Button::Left
        }
    );
    assert_eq!(
        parse("drag", &words("3 --to 8 --right")).unwrap(),
        Step::Drag {
            from: Target::Number(3),
            to: Target::Number(8),
            button: Button::Right
        }
    );
    assert_eq!(
        parse("drag", &words("10 20 30 40")).unwrap(),
        Step::Drag {
            from: Target::Point(10.0, 20.0),
            to: Target::Point(30.0, 40.0),
            button: Button::Left
        }
    );
    assert!(parse("drag", &words("10 20")).is_err());
    assert!(parse("drag", &words("--to 4")).is_err());
}

#[test]
fn scroll_takes_a_direction_after_an_optional_target() {
    assert_eq!(
        parse("scroll", &words("down")).unwrap(),
        Step::Scroll {
            at: None,
            direction: Direction::Down,
            notches: 3
        }
    );
    assert_eq!(
        parse("scroll", &words("12 up 5")).unwrap(),
        Step::Scroll {
            at: Some(Target::Number(12)),
            direction: Direction::Up,
            notches: 5
        }
    );
    assert_eq!(
        parse("scroll", &words("100 200 left")).unwrap(),
        Step::Scroll {
            at: Some(Target::Point(100.0, 200.0)),
            direction: Direction::Left,
            notches: 3
        }
    );
    assert!(parse("scroll", &words("12")).is_err());
    assert!(parse("scroll", &words("down 500")).is_err());
}

#[test]
fn set_takes_a_target_and_the_text_that_follows() {
    let step = parse("set", &[words("Name")[0].clone(), "Ada Lovelace".into()]).unwrap();
    assert_eq!(
        step,
        Step::Set {
            target: Target::Text("Name".into()),
            text: "Ada Lovelace".into()
        }
    );
    let empty = parse("set", &["#name".into(), String::new()]).unwrap();
    assert_eq!(
        empty,
        Step::Set {
            target: Target::Id("name".into()),
            text: String::new()
        }
    );
    assert!(parse("set", &words("12")).is_err());
    assert!(parse("set", &[]).is_err());
}

#[test]
fn until_waits_for_one_thing() {
    let until = |text: &str| parse("until", &words(text)).unwrap();
    assert_eq!(
        until(""),
        Step::Until {
            wait: Wait::Settle,
            timeout: None
        }
    );
    assert_eq!(
        until("--text Done --timeout 5"),
        Step::Until {
            wait: Wait::Text("Done".into()),
            timeout: Some(Duration::from_secs(5))
        }
    );
    assert_eq!(
        until("--gone Loading").clone(),
        Step::Until {
            wait: Wait::Gone("Loading".into()),
            timeout: None
        }
    );
    assert_eq!(
        until("--id save"),
        Step::Until {
            wait: Wait::Id("save".into()),
            timeout: None
        }
    );
    assert_eq!(
        until("--id-gone save"),
        Step::Until {
            wait: Wait::IdGone("save".into()),
            timeout: None
        }
    );
    for bad in [
        "--text a --gone b",
        "--id a --id-gone a",
        "--timeout soon",
        "--text",
        "stray",
    ] {
        assert!(parse("until", &words(bad)).is_err(), "{bad}");
    }
    assert!(parse("until", &["--id".into(), String::new()]).is_err());
}

#[test]
fn look_takes_its_options() {
    let Step::Look { options, image } = parse(
        "look",
        &words("--changes --app Mousepad --region 10 20 300 200 --ocr --image=/tmp/a.png"),
    )
    .unwrap() else {
        panic!("a look");
    };
    assert!(options.changes && options.ocr && !options.all);
    assert_eq!(options.application.as_deref(), Some("Mousepad"));
    assert_eq!(options.region, Some(Rect::new(10, 20, 300, 200)));
    assert_eq!(image, Some(Some(PathBuf::from("/tmp/a.png"))));
    let Step::Look { image, options } = parse("look", &words("--all --image")).unwrap() else {
        panic!()
    };
    assert_eq!(image, Some(None));
    assert!(options.all);
    assert!(matches!(
        parse("look", &[]).unwrap(),
        Step::Look { image: None, .. }
    ));
    assert!(parse("look", &words("--all --app X")).is_err());
    assert!(parse("look", &words("--region 1 2 3")).is_err());
    assert!(parse("look", &words("--region 1 2 0 5")).is_err());
}

#[test]
fn a_line_says_what_an_element_is_and_where() {
    assert_eq!(
        line(12, &entry()),
        "[12] button \"Save\" #settings-save 640,400 80x24"
    );
    let mut field = entry();
    field.role = "textfield".into();
    field.name = None;
    field.identifier = None;
    field.value = Some("hello".into());
    field.states = vec!["focused".into()];
    assert_eq!(line(3, &field), "[3] textfield =\"hello\" focused 640,400 80x24");
    field.frame = None;
    assert_eq!(line(4, &field), "[4] textfield =\"hello\" focused");
}

#[test]
fn an_element_in_json_has_its_number_label_id_and_place() {
    assert_eq!(
        element_json(12, &entry()),
        json!({
            "number": 12, "role": "button", "label": "Save", "id": "settings-save",
            "x": 640, "y": 400, "width": 80, "height": 24,
            "application": "Editor", "depth": 2
        })
    );
    let mut bare = entry();
    bare.name = None;
    bare.identifier = Some(String::new());
    bare.frame = None;
    let object = element_json(1, &bare);
    assert!(object["label"].is_null() && object["id"].is_null() && object["x"].is_null());
}

#[test]
fn a_look_has_a_header_and_marks_what_changed() {
    let screen = Screen {
        width: 2048,
        height: 1280,
        scale: 2.0,
    };
    let mut found = Found {
        sequence: 3,
        applications: vec!["Finder".into(), "TextEdit".into()],
        front: Some("TextEdit".into()),
        elements: vec![Numbered {
            number: 12,
            entry: entry(),
        }],
        ..Found::default()
    };
    let text = look_text("dev", "macOS", &screen, &found, false);
    assert_eq!(text[0], "dev · macOS · screen 1024x640 (2x) · look 3");
    assert_eq!(text[1], "apps: Finder, TextEdit*");
    assert_eq!(text[2], "[12] button \"Save\" #settings-save 640,400 80x24");
    found.changed = vec![12];
    found.removed = vec![Numbered {
        number: 7,
        entry: entry(),
    }];
    let text = look_text("dev", "macOS", &screen, &found, true);
    assert!(text[2].starts_with("~ [12]"));
    assert!(text[3].starts_with("- [7]"));
    found.elements.clear();
    found.removed.clear();
    assert_eq!(
        look_text("dev", "macOS", &screen, &found, true).last().unwrap(),
        "no changes"
    );
    let plain_screen = Screen {
        width: 1280,
        height: 800,
        scale: 1.0,
    };
    assert_eq!(
        look_text("dev", "Linux", &plain_screen, &found, false)[0],
        "dev · Linux · screen 1280x800 · look 3"
    );
}

#[test]
fn a_look_in_json_is_one_object() {
    let screen = Screen {
        width: 2048,
        height: 1280,
        scale: 2.0,
    };
    let found = Found {
        sequence: 1,
        applications: vec!["TextEdit".into()],
        front: Some("TextEdit".into()),
        elements: vec![Numbered {
            number: 1,
            entry: entry(),
        }],
        notes: vec!["a note".into()],
        ..Found::default()
    };
    let object = look_json("dev", "macOS", &screen, &found, None, false);
    assert_eq!(object["width"], 1024);
    assert_eq!(object["scale"], 2.0);
    assert_eq!(object["elements"][0]["number"], 1);
    assert_eq!(object["notes"][0], "a note");
    assert!(object.get("removed").is_none() && object.get("image").is_none());
    let changes = look_json(
        "dev",
        "macOS",
        &screen,
        &found,
        Some(std::path::Path::new("/tmp/a.png")),
        true,
    );
    assert_eq!(changes["removed"], json!([]));
    assert_eq!(changes["image"], "/tmp/a.png");
}

#[test]
fn exit_statuses_say_how_a_command_ended() {
    let error = |code| host::Error::new(code, "x");
    let wait = parse("until", &words("--text a")).unwrap();
    let click = parse("click", &words("12")).unwrap();
    // Only a wait ends with 124, and only when it ran out of time.
    assert_eq!(status_of(&error(ErrorCode::TimedOut), &wait), 124);
    assert_eq!(status_of(&error(ErrorCode::TimedOut), &click), 1);
    // A run-time argument that was wrong is a failed step, not a usage error.
    for step in [&wait, &click] {
        assert_eq!(status_of(&error(ErrorCode::InvalidArgument), step), 1);
    }
    for code in [
        ErrorCode::NotRunning,
        ErrorCode::Protocol,
        ErrorCode::Unsupported,
        ErrorCode::Engine,
        ErrorCode::Limit,
    ] {
        assert_eq!(status_of(&error(code), &click), 125, "{code:?}");
    }
    for code in [ErrorCode::NotFound, ErrorCode::Ambiguous, ErrorCode::Guest] {
        assert_eq!(status_of(&error(code), &click), 1, "{code:?}");
    }
}

#[test]
fn the_words_of_a_plain_step_are_checked_before_anything_is_done() {
    for (command, line) in [
        ("type", ""),
        ("key", ""),
        ("open", ""),
        ("open", "a b"),
        ("screenshot", "a b"),
    ] {
        let error = parse(command, &words(line)).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{command} {line}");
    }
    assert!(parse("type", &words("hello")).is_ok());
    assert!(parse("type", &words("-- --then")).is_ok());
    assert!(parse("key", &words("ctrl+s Return")).is_ok());
    assert!(parse("open", &words("TextEdit")).is_ok());
    assert!(parse("screenshot", &words("")).is_ok());
    // A key that no keyboard has is found out when it is pressed, which is a step that failed.
    assert!(parse("key", &words("NoSuchKey")).is_ok());
}

#[test]
fn only_a_bare_return_may_open_a_menu() {
    assert!(is_return(&words("Return")));
    assert!(is_return(&words("enter")));
    for other in [
        "",
        "Return Return",
        "shift+Return",
        "ctrl+Return",
        "space",
        "Escape",
    ] {
        assert!(!is_return(&words(other)), "{other:?}");
    }
}

#[test]
fn a_picture_on_the_standard_output_cant_be_one_of_several_steps() {
    let words = |text: &str| text.split(' ').map(String::from).collect::<Vec<_>>();
    assert!(parse_chain("screenshot", &words("dev -")).is_ok());
    assert!(parse_chain("look", &words("dev --then screenshot - --then look")).is_err());
    assert!(parse_chain("screenshot", &words("dev - --then look")).is_err());
    assert!(parse_chain("look", &words("dev --then screenshot shot.png")).is_ok());
}
