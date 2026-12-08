use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use proto::desktop::{Part, Tree};

use super::*;

fn part(role: &str, name: &str, bounds: [i64; 4]) -> Part {
    Part {
        id: format!("{role}:{name}:{}", bounds[1]),
        role: role.into(),
        name: Some(name.into()),
        bounds: Some(bounds),
        ..Part::default()
    }
}

fn with_id(mut part: Part, identifier: &str) -> Part {
    part.identifier = Some(identifier.into());
    part
}

fn app(name: &str, children: Vec<Part>) -> Part {
    Part {
        id: name.into(),
        role: "AXApplication".into(),
        name: Some(name.into()),
        states: vec!["active".into()],
        children,
        ..Part::default()
    }
}

fn tree(children: Vec<Part>) -> Tree {
    Tree {
        applications: vec![app("Editor", children)],
        ..Tree::default()
    }
}

#[derive(Clone)]
struct Fake {
    tree: Rc<RefCell<Tree>>,
    ocr: Rc<RefCell<Option<Vec<OcrLine>>>>,
    /// What the pixels are: changes while a test says the screen moves.
    pixels: Rc<RefCell<u64>>,
    moving: Rc<RefCell<bool>>,
}

impl Fake {
    fn new(tree: Tree) -> Self {
        Self {
            tree: Rc::new(RefCell::new(tree)),
            ocr: Rc::new(RefCell::new(Some(Vec::new()))),
            pixels: Rc::new(RefCell::new(1)),
            moving: Rc::new(RefCell::new(false)),
        }
    }
    fn show(&self, tree: Tree) {
        *self.tree.borrow_mut() = tree;
    }
}

impl Source for Fake {
    fn screen(&mut self) -> Result<Screen> {
        Ok(Screen {
            width: 2000,
            height: 1200,
            scale: 2.0,
        })
    }
    fn settle(&mut self) -> Result<()> {
        Ok(())
    }
    fn read(&mut self, _scope: Scope, _app: Option<&str>) -> Result<Reading> {
        Ok(Reading {
            tree: Some(self.tree.borrow().clone()),
            problem: None,
        })
    }
    fn sample(&mut self) -> Result<Option<u64>> {
        if *self.moving.borrow() {
            *self.pixels.borrow_mut() += 1;
        }
        Ok(Some(*self.pixels.borrow()))
    }
    fn ocr(&mut self, _area: Option<Rect>) -> Option<Vec<OcrLine>> {
        self.ocr.borrow().clone()
    }
}

fn buttons() -> Tree {
    tree(vec![
        part("AXButton", "Save", [100, 100, 80, 24]),
        part("AXButton", "Save as", [200, 100, 80, 24]),
        part("AXButton", "Cancel", [300, 100, 80, 24]),
        part("AXTextField", "Name", [100, 200, 200, 24]),
    ])
}

fn look(fake: &mut Fake, state: &mut Look) -> Found {
    state.look(fake, &LookOptions::default()).unwrap()
}

#[test]
fn a_look_numbers_what_is_on_screen_and_says_where_in_points() {
    let mut fake = Fake::new(buttons());
    let mut state = Look::default();
    let found = look(&mut fake, &mut state);
    let numbers: Vec<u32> = found.elements.iter().map(|line| line.number).collect();
    assert_eq!(numbers, vec![1, 2, 3, 4]);
    assert_eq!(found.elements[0].entry.role, "button");
    assert_eq!(found.elements[3].entry.role, "textfield");
    assert_eq!(found.front.as_deref(), Some("Editor"));
}

#[test]
fn numbers_stay_with_an_element_and_are_not_reused() {
    let mut fake = Fake::new(buttons());
    let mut state = Look::default();
    look(&mut fake, &mut state);
    // Save goes, a new button comes, Cancel moves.
    fake.show(tree(vec![
        part("AXButton", "Open", [100, 100, 80, 24]),
        part("AXButton", "Save as", [200, 100, 80, 24]),
        part("AXButton", "Cancel", [300, 140, 80, 24]),
        part("AXTextField", "Name", [100, 200, 200, 24]),
    ]));
    let second = look(&mut fake, &mut state);
    let by_name = |name: &str| {
        second
            .elements
            .iter()
            .find(|line| line.entry.name.as_deref() == Some(name))
            .unwrap()
            .number
    };
    assert_eq!(by_name("Save as"), 2);
    assert_eq!(by_name("Cancel"), 3);
    assert_eq!(by_name("Name"), 4);
    assert_eq!(
        by_name("Open"),
        5,
        "a number that was Save's is never given to Open"
    );
}

#[test]
fn changes_marks_what_came_changed_and_went() {
    let mut fake = Fake::new(buttons());
    let mut state = Look::default();
    look(&mut fake, &mut state);
    let mut field = part("AXTextField", "Name", [100, 200, 200, 24]);
    field.value = Some("hello".into());
    fake.show(tree(vec![
        part("AXButton", "Save as", [200, 100, 80, 24]),
        part("AXButton", "Cancel", [300, 100, 80, 24]),
        field,
        part("AXButton", "Open", [400, 100, 80, 24]),
    ]));
    let found = state
        .look(
            &mut fake,
            &LookOptions {
                changes: true,
                ..LookOptions::default()
            },
        )
        .unwrap();
    let shown: Vec<u32> = found.elements.iter().map(|line| line.number).collect();
    assert_eq!(shown, vec![4, 5], "only the changed field and the new button");
    assert_eq!(found.changed, vec![4]);
    assert_eq!(
        found.removed.iter().map(|line| line.number).collect::<Vec<_>>(),
        vec![1]
    );
}

#[test]
fn a_number_is_acted_on_where_it_is_now() {
    let mut fake = Fake::new(buttons());
    let mut state = Look::default();
    look(&mut fake, &mut state);
    fake.show(tree(vec![
        part("AXButton", "Save", [100, 500, 80, 24]),
        part("AXButton", "Save as", [200, 100, 80, 24]),
        part("AXButton", "Cancel", [300, 100, 80, 24]),
        part("AXTextField", "Name", [100, 200, 200, 24]),
    ]));
    let located = state.locate(&mut fake, &Target::Number(1)).unwrap();
    assert_eq!(located.place, Some((140.0, 512.0)));
}

#[test]
fn a_number_whose_element_has_gone_fails_and_never_lands_elsewhere() {
    let mut fake = Fake::new(buttons());
    let mut state = Look::default();
    look(&mut fake, &mut state);
    fake.show(tree(vec![
        part("AXButton", "Cancel", [300, 100, 80, 24]),
        part("AXTextField", "Name", [100, 200, 200, 24]),
    ]));
    let error = state.locate(&mut fake, &Target::Number(1)).unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);
    assert!(error.message.contains("[1]"));
    let unknown = state.locate(&mut fake, &Target::Number(99)).unwrap_err();
    assert_eq!(unknown.code, ErrorCode::NotFound);
}

#[test]
fn a_number_that_can_no_longer_be_told_apart_from_its_like_fails() {
    let rows = |tops: [i64; 3]| {
        tree(vec![
            part("AXButton", "Delete", [500, tops[0], 60, 20]),
            part("AXButton", "Delete", [500, tops[1], 60, 20]),
            part("AXButton", "Delete", [500, tops[2], 60, 20]),
        ])
    };
    let mut fake = Fake::new(rows([100, 140, 180]));
    let mut state = Look::default();
    look(&mut fake, &mut state);
    // The same three, where they were: each is found.
    assert_eq!(
        state.locate(&mut fake, &Target::Number(2)).unwrap().place,
        Some((530.0, 150.0))
    );
    // They have moved, and which is which can't be told.
    fake.show(rows([100, 150, 300]));
    let error = state.locate(&mut fake, &Target::Number(2)).unwrap_err();
    assert_eq!(error.code, ErrorCode::Ambiguous);
    // One went: the others can't be told either.
    fake.show(tree(vec![
        part("AXButton", "Delete", [500, 100, 60, 20]),
        part("AXButton", "Delete", [500, 140, 60, 20]),
    ]));
    assert!(state.locate(&mut fake, &Target::Number(3)).is_err());
}

#[test]
fn several_text_matches_fail_and_list_their_numbers() {
    let mut fake = Fake::new(tree(vec![
        part("AXButton", "Delete file", [100, 100, 80, 24]),
        part("AXButton", "Delete folder", [200, 100, 80, 24]),
    ]));
    let mut state = Look::default();
    look(&mut fake, &mut state);
    let error = state
        .locate(&mut fake, &Target::Text("delete".into()))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Ambiguous);
    assert!(
        error.message.contains("[1]") && error.message.contains("[2]"),
        "{}",
        error.message
    );
    // After the failure the numbers are what to use.
    assert!(state.locate(&mut fake, &Target::Number(2)).is_ok());
}

#[test]
fn an_exact_text_beats_a_partial_one_in_any_case() {
    let mut fake = Fake::new(buttons());
    let mut state = Look::default();
    let located = state.locate(&mut fake, &Target::Text("SAVE".into())).unwrap();
    assert_eq!(located.entry.unwrap().name.as_deref(), Some("Save"));
    let partial = state.locate(&mut fake, &Target::Text("cancel".into())).unwrap();
    assert_eq!(partial.entry.unwrap().name.as_deref(), Some("Cancel"));
    let none = state
        .locate(&mut fake, &Target::Text("nothing like it".into()))
        .unwrap_err();
    assert_eq!(none.code, ErrorCode::NotFound);
}

#[test]
fn what_takes_a_click_is_chosen_over_what_only_says_so() {
    let mut fake = Fake::new(tree(vec![
        part("AXStaticText", "Save the file", [100, 50, 200, 20]),
        part("AXButton", "Save the file", [100, 100, 80, 24]),
    ]));
    let mut state = Look::default();
    let located = state.locate(&mut fake, &Target::Text("save the".into())).unwrap();
    assert_eq!(located.entry.unwrap().role, "button");
}

#[test]
fn an_id_is_exact_and_case_sensitive() {
    let mut fake = Fake::new(tree(vec![
        with_id(part("AXButton", "Save", [100, 100, 80, 24]), "settings-save"),
        with_id(part("AXButton", "Other", [200, 100, 80, 24]), "settings-saved"),
    ]));
    let mut state = Look::default();
    let found = state
        .locate(&mut fake, &Target::Id("settings-save".into()))
        .unwrap();
    assert_eq!(found.entry.unwrap().name.as_deref(), Some("Save"));
    assert_eq!(
        state
            .locate(&mut fake, &Target::Id("Settings-Save".into()))
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        state
            .locate(&mut fake, &Target::Id("settings".into()))
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}

#[test]
fn an_id_that_several_have_fails_with_their_numbers() {
    let mut fake = Fake::new(tree(vec![
        with_id(part("AXButton", "Delete", [100, 100, 80, 24]), "delete"),
        with_id(part("AXButton", "Delete", [100, 200, 80, 24]), "delete"),
    ]));
    let mut state = Look::default();
    let error = state.locate(&mut fake, &Target::Id("delete".into())).unwrap_err();
    assert_eq!(error.code, ErrorCode::Ambiguous);
    assert!(error.message.contains("[1]") && error.message.contains("[2]"));
}

#[test]
fn a_point_must_be_on_the_screen() {
    let mut fake = Fake::new(buttons());
    let mut state = Look::default();
    assert_eq!(
        state.locate(&mut fake, &Target::Point(10.0, 20.0)).unwrap().place,
        Some((10.0, 20.0))
    );
    // 2000x1200 pixels at 2 pixels a point.
    assert_eq!(
        state
            .locate(&mut fake, &Target::Point(1000.0, 10.0))
            .unwrap_err()
            .code,
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        state
            .locate(&mut fake, &Target::Point(-1.0, 10.0))
            .unwrap_err()
            .code,
        ErrorCode::InvalidArgument
    );
}

#[test]
fn what_is_off_the_screen_is_left_out() {
    let mut fake = Fake::new(tree(vec![
        part("AXButton", "On", [100, 100, 80, 24]),
        part("AXButton", "Off", [5000, 100, 80, 24]),
    ]));
    let mut state = Look::default();
    let found = look(&mut fake, &mut state);
    assert_eq!(found.elements.len(), 1);
}

#[test]
fn what_only_the_pixels_know_is_added_as_ocr() {
    let mut fake = Fake::new(buttons());
    *fake.ocr.borrow_mut() = Some(vec![
        OcrLine {
            text: "Save".into(),
            frame: Rect::new(105, 104, 30, 14),
        },
        OcrLine {
            text: "Only in pixels".into(),
            frame: Rect::new(10, 600, 100, 14),
        },
    ]);
    let mut state = Look::default();
    let found = state
        .look(
            &mut fake,
            &LookOptions {
                ocr: true,
                ..LookOptions::default()
            },
        )
        .unwrap();
    let ocr: Vec<_> = found
        .elements
        .iter()
        .filter(|line| line.entry.role == "ocr")
        .collect();
    assert_eq!(ocr.len(), 1);
    assert_eq!(ocr[0].entry.name.as_deref(), Some("Only in pixels"));
    // Said to be found there.
    let located = state
        .locate(&mut fake, &Target::Text("only in pixels".into()))
        .unwrap();
    assert!(located.place.is_some());
}

#[test]
fn targets_parse_from_the_words_of_a_command() {
    let words = |text: &[&str]| text.iter().map(|word| word.to_string()).collect::<Vec<_>>();
    assert_eq!(Target::parse(&words(&["12"])).unwrap(), Target::Number(12));
    assert_eq!(
        Target::parse(&words(&["#settings-save"])).unwrap(),
        Target::Id("settings-save".into())
    );
    assert_eq!(
        Target::parse(&words(&["Save"])).unwrap(),
        Target::Text("Save".into())
    );
    assert_eq!(
        Target::parse(&words(&["Save all"])).unwrap(),
        Target::Text("Save all".into())
    );
    assert_eq!(
        Target::parse(&words(&["640", "400"])).unwrap(),
        Target::Point(640.0, 400.0)
    );
    assert_eq!(
        Target::parse(&words(&["640.5", "400"])).unwrap(),
        Target::Point(640.5, 400.0)
    );
    for bad in [
        words(&[]),
        words(&["#"]),
        words(&["a", "b"]),
        words(&["1", "2", "3"]),
        words(&[" "]),
    ] {
        assert_eq!(
            Target::parse(&bad).unwrap_err().code,
            ErrorCode::InvalidArgument,
            "{bad:?}"
        );
    }
}

#[test]
fn roles_read_the_same_on_every_system() {
    for (said, shown) in [
        ("AXButton", "button"),
        ("Button", "button"),
        ("push button", "button"),
        ("AXTextField", "textfield"),
        ("Edit", "textfield"),
        ("text", "text"),
        ("check box", "checkbox"),
        ("AXMenuItem", "menuitem"),
        ("MenuItem", "menuitem"),
        ("menu item", "menuitem"),
        ("AXStaticText", "text"),
    ] {
        assert_eq!(role_shown(said).as_deref(), Some(shown), "{said}");
    }
    assert_eq!(role_shown("AXGroup"), None);
    assert_eq!(role_shown("panel"), None);
}

#[test]
fn text_for_a_terminal_is_made_safe() {
    assert_eq!(shown_line("a\nb\u{1b}[31m\tc", 20), "a b[31m c");
    assert_eq!(shown_line("abcdef", 4), "abc…");
    assert_eq!(shown_line("x\u{202e}y", 10), "xy");
}

#[test]
fn the_screen_in_points_is_its_pixels_over_the_scale() {
    let screen = Screen {
        width: 2048,
        height: 1280,
        scale: 2.0,
    };
    assert_eq!(screen.points(), Rect::new(0, 0, 1024, 640));
    let plain = Screen {
        width: 1280,
        height: 800,
        scale: 1.0,
    };
    assert_eq!(plain.points(), Rect::new(0, 0, 1280, 800));
}

const SHORT: Duration = Duration::from_millis(900);

#[test]
fn waiting_for_an_id_to_show_and_to_go() {
    let mut fake = Fake::new(tree(vec![with_id(
        part("AXButton", "Save", [100, 100, 80, 24]),
        "save",
    )]));
    let mut state = Look::default();
    let shown = state.until(&mut fake, &Wait::Id("save".into()), SHORT).unwrap();
    assert!(shown.met, "{}", shown.message);
    let missing = state
        .until(&mut fake, &Wait::Id("Save".into()), Duration::from_millis(500))
        .unwrap();
    assert!(!missing.met, "an id is exact and case-sensitive");
    assert!(missing.message.contains("Waited"));
    let gone = state
        .until(&mut fake, &Wait::IdGone("nothing".into()), SHORT)
        .unwrap();
    assert!(gone.met);
    let kept = state
        .until(
            &mut fake,
            &Wait::IdGone("save".into()),
            Duration::from_millis(500),
        )
        .unwrap();
    assert!(!kept.met);
}

#[test]
fn waiting_for_a_text_looks_at_the_parts_and_at_the_pixels() {
    let mut fake = Fake::new(buttons());
    let mut state = Look::default();
    assert!(
        state
            .until(&mut fake, &Wait::Text("cancel".into()), SHORT)
            .unwrap()
            .met
    );
    assert!(
        !state
            .until(&mut fake, &Wait::Text("Done".into()), Duration::from_millis(500))
            .unwrap()
            .met
    );
    *fake.ocr.borrow_mut() = Some(vec![OcrLine {
        text: "All done".into(),
        frame: Rect::new(0, 0, 50, 10),
    }]);
    assert!(
        state
            .until(&mut fake, &Wait::Text("done".into()), Duration::from_secs(3))
            .unwrap()
            .met
    );
    assert!(
        !state
            .until(&mut fake, &Wait::Gone("Save".into()), Duration::from_millis(500))
            .unwrap()
            .met
    );
    assert!(
        state
            .until(
                &mut fake,
                &Wait::Gone("nothing like it".into()),
                Duration::from_secs(3)
            )
            .unwrap()
            .met
    );
}

#[test]
fn nothing_is_gone_when_nothing_can_be_read() {
    let fake = Fake::new(Tree::default());
    *fake.ocr.borrow_mut() = None;
    let mut state = Look::default();
    let reading = Fake { ..fake.clone() };
    struct Blind(Fake);
    impl Source for Blind {
        fn screen(&mut self) -> Result<Screen> {
            self.0.screen()
        }
        fn settle(&mut self) -> Result<()> {
            Ok(())
        }
        fn read(&mut self, _: Scope, _: Option<&str>) -> Result<Reading> {
            Ok(Reading {
                tree: None,
                problem: Some("no".into()),
            })
        }
        fn sample(&mut self) -> Result<Option<u64>> {
            self.0.sample()
        }
        fn ocr(&mut self, _: Option<Rect>) -> Option<Vec<OcrLine>> {
            None
        }
    }
    let mut blind = Blind(reading);
    let waited = state
        .until(&mut blind, &Wait::Gone("Save".into()), Duration::from_millis(700))
        .unwrap();
    assert!(!waited.met);
}

#[test]
fn waiting_for_the_screen_to_settle() {
    let mut fake = Fake::new(buttons());
    let mut state = Look::default();
    let waited = state
        .until(&mut fake, &Wait::Settle, Duration::from_secs(3))
        .unwrap();
    assert!(
        waited.met && waited.took >= Duration::from_millis(400),
        "{waited:?}"
    );
    // A screen that never stops is no failure.
    *fake.moving.borrow_mut() = true;
    let waited = state
        .until(&mut fake, &Wait::Settle, Duration::from_millis(600))
        .unwrap();
    assert!(
        waited.met && waited.message.contains("still changing"),
        "{waited:?}"
    );
}

#[test]
fn the_parts_are_not_read_while_the_screen_moves() {
    let mut fake = Fake::new(buttons());
    *fake.moving.borrow_mut() = true;
    let mut state = Look::default();
    let waited = state
        .until(&mut fake, &Wait::Text("save".into()), Duration::from_millis(600))
        .unwrap();
    assert!(!waited.met);
}

#[test]
fn a_field_keeps_its_value_when_it_is_what_it_is_called_and_a_button_does_not() {
    let mut field = part("AXTextField", "Name", [100, 200, 200, 24]);
    field.value = Some("Name".into());
    let mut button = part("AXButton", "Save", [100, 100, 80, 24]);
    button.value = Some("Save".into());
    let mut secret = part("AXTextField", "Password", [100, 300, 200, 24]);
    secret.states = vec!["secure".into()];
    let mut fake = Fake::new(tree(vec![button, field, secret]));
    let found = look(&mut fake, &mut Look::default());
    let entry = |role: &str| {
        &found
            .elements
            .iter()
            .find(|line| line.entry.role == role)
            .unwrap()
            .entry
    };
    assert_eq!(entry("button").value, None);
    assert_eq!(entry("textfield").value.as_deref(), Some("Name"));
    assert!(
        found
            .elements
            .iter()
            .any(|line| line.entry.states.contains(&"secure".to_string()))
    );
}
