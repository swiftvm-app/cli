//! Keys and buttons for the guests that have no VNC server to take X keysyms: the Mac's virtual
//! keys, and QEMU's key names. Both are those of a US keyboard, which is what a desktop that
//! `type` and `key` press keys of is taken to have.
//!
//! [`Pointer`] and [`translate`] turn the events of the control protocol ([`Input`]) into what
//! an engine does: put the pointer somewhere, press or let go of a button, turn the wheel, press
//! or let go of a key. Shift is held for a character that needs it and was typed without it.

use proto::{Input, buttons};

/// The keysym of the left Shift key.
const SHIFT: u32 = 0xffe1;

/// One thing for an engine to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    /// Put the pointer at a pixel of the screen.
    Move {
        x: u32,
        y: u32,
    },
    /// Press or let go of a button where the pointer is.
    Button {
        button: Button,
        down: bool,
    },
    /// Turn the wheel by so many notches: up and to the left are negative.
    Wheel {
        x: i32,
        y: i32,
    },
    /// Press or let go of the key with this keysym.
    Key {
        keysym: u32,
        down: bool,
    },
    Pause {
        milliseconds: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Button {
    Left,
    Middle,
    Right,
}

/// What the keyboard and the pointer hold between one request and the next.
#[derive(Debug, Default)]
pub(crate) struct Held {
    buttons: u8,
    shift: bool,
    /// The key that Shift is held down for, and let go of with it.
    shifted: Option<u32>,
}

/// The actions that `events` make, with what is held before them and after.
pub(crate) fn translate(events: &[Input], held: &mut Held) -> Vec<Action> {
    let mut actions = Vec::new();
    for event in events {
        match *event {
            Input::Pause { milliseconds } => actions.push(Action::Pause { milliseconds }),
            Input::Pointer { x, y, buttons } => {
                actions.push(Action::Move { x, y });
                let changed = buttons ^ held.buttons;
                for (bit, button) in [
                    (buttons::LEFT, Button::Left),
                    (buttons::MIDDLE, Button::Middle),
                    (buttons::RIGHT, Button::Right),
                ] {
                    if changed & bit != 0 {
                        actions.push(Action::Button {
                            button,
                            down: buttons & bit != 0,
                        });
                    }
                }
                // A wheel's button is pressed and let go of: that is one notch.
                let notch = |bit: u8| i32::from(changed & buttons & bit != 0);
                let (x, y) = (
                    notch(buttons::WHEEL_RIGHT) - notch(buttons::WHEEL_LEFT),
                    notch(buttons::WHEEL_DOWN) - notch(buttons::WHEEL_UP),
                );
                if x != 0 || y != 0 {
                    actions.push(Action::Wheel { x, y });
                }
                held.buttons = buttons;
            }
            Input::Key { keysym, down } => {
                if keysym == SHIFT {
                    held.shift = down;
                }
                let needs_shift = down && !held.shift && shifted(keysym);
                if needs_shift {
                    actions.push(Action::Key {
                        keysym: SHIFT,
                        down: true,
                    });
                    held.shifted = Some(keysym);
                }
                actions.push(Action::Key { keysym, down });
                if !down && held.shifted == Some(keysym) {
                    held.shifted = None;
                    actions.push(Action::Key {
                        keysym: SHIFT,
                        down: false,
                    });
                }
            }
        }
    }
    actions
}

/// A key of a US keyboard.
struct Key {
    /// What it is called to QEMU.
    qcode: &'static str,
    /// Its number on a Mac, which is what the Mac's guest goes by.
    #[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
    mac: u16,
}

/// The keys that type a character without Shift, by that character.
const PLAIN: &[(char, Key)] = &[
    ('a', Key { qcode: "a", mac: 0 }),
    ('b', Key { qcode: "b", mac: 11 }),
    ('c', Key { qcode: "c", mac: 8 }),
    ('d', Key { qcode: "d", mac: 2 }),
    ('e', Key { qcode: "e", mac: 14 }),
    ('f', Key { qcode: "f", mac: 3 }),
    ('g', Key { qcode: "g", mac: 5 }),
    ('h', Key { qcode: "h", mac: 4 }),
    ('i', Key { qcode: "i", mac: 34 }),
    ('j', Key { qcode: "j", mac: 38 }),
    ('k', Key { qcode: "k", mac: 40 }),
    ('l', Key { qcode: "l", mac: 37 }),
    ('m', Key { qcode: "m", mac: 46 }),
    ('n', Key { qcode: "n", mac: 45 }),
    ('o', Key { qcode: "o", mac: 31 }),
    ('p', Key { qcode: "p", mac: 35 }),
    ('q', Key { qcode: "q", mac: 12 }),
    ('r', Key { qcode: "r", mac: 15 }),
    ('s', Key { qcode: "s", mac: 1 }),
    ('t', Key { qcode: "t", mac: 17 }),
    ('u', Key { qcode: "u", mac: 32 }),
    ('v', Key { qcode: "v", mac: 9 }),
    ('w', Key { qcode: "w", mac: 13 }),
    ('x', Key { qcode: "x", mac: 7 }),
    ('y', Key { qcode: "y", mac: 16 }),
    ('z', Key { qcode: "z", mac: 6 }),
    ('0', Key { qcode: "0", mac: 29 }),
    ('1', Key { qcode: "1", mac: 18 }),
    ('2', Key { qcode: "2", mac: 19 }),
    ('3', Key { qcode: "3", mac: 20 }),
    ('4', Key { qcode: "4", mac: 21 }),
    ('5', Key { qcode: "5", mac: 23 }),
    ('6', Key { qcode: "6", mac: 22 }),
    ('7', Key { qcode: "7", mac: 26 }),
    ('8', Key { qcode: "8", mac: 28 }),
    ('9', Key { qcode: "9", mac: 25 }),
    (
        '-',
        Key {
            qcode: "minus",
            mac: 27,
        },
    ),
    (
        '=',
        Key {
            qcode: "equal",
            mac: 24,
        },
    ),
    (
        '[',
        Key {
            qcode: "bracket_left",
            mac: 33,
        },
    ),
    (
        ']',
        Key {
            qcode: "bracket_right",
            mac: 30,
        },
    ),
    (
        '\\',
        Key {
            qcode: "backslash",
            mac: 42,
        },
    ),
    (
        ';',
        Key {
            qcode: "semicolon",
            mac: 41,
        },
    ),
    (
        '\'',
        Key {
            qcode: "apostrophe",
            mac: 39,
        },
    ),
    (
        '`',
        Key {
            qcode: "grave_accent",
            mac: 50,
        },
    ),
    (
        ',',
        Key {
            qcode: "comma",
            mac: 43,
        },
    ),
    (
        '.',
        Key {
            qcode: "dot",
            mac: 47,
        },
    ),
    (
        '/',
        Key {
            qcode: "slash",
            mac: 44,
        },
    ),
    (
        ' ',
        Key {
            qcode: "spc",
            mac: 49,
        },
    ),
];

/// What Shift makes of a key of [`PLAIN`], by the character it makes.
const SHIFTED: &[(char, char)] = &[
    ('!', '1'),
    ('@', '2'),
    ('#', '3'),
    ('$', '4'),
    ('%', '5'),
    ('^', '6'),
    ('&', '7'),
    ('*', '8'),
    ('(', '9'),
    (')', '0'),
    ('_', '-'),
    ('+', '='),
    ('{', '['),
    ('}', ']'),
    ('|', '\\'),
    (':', ';'),
    ('"', '\''),
    ('~', '`'),
    ('<', ','),
    ('>', '.'),
    ('?', '/'),
];

/// The keys that have a name rather than a character: by keysym.
const NAMED: &[(u32, Key)] = &[
    (
        0xff0d,
        Key {
            qcode: "ret",
            mac: 36,
        },
    ),
    (
        0xff1b,
        Key {
            qcode: "esc",
            mac: 53,
        },
    ),
    (
        0xff09,
        Key {
            qcode: "tab",
            mac: 48,
        },
    ),
    (
        0xff08,
        Key {
            qcode: "backspace",
            mac: 51,
        },
    ),
    (
        0xffff,
        Key {
            qcode: "delete",
            mac: 117,
        },
    ),
    (
        0xff63,
        Key {
            qcode: "insert",
            mac: 114,
        },
    ),
    (
        0xff50,
        Key {
            qcode: "home",
            mac: 115,
        },
    ),
    (
        0xff57,
        Key {
            qcode: "end",
            mac: 119,
        },
    ),
    (
        0xff55,
        Key {
            qcode: "pgup",
            mac: 116,
        },
    ),
    (
        0xff56,
        Key {
            qcode: "pgdn",
            mac: 121,
        },
    ),
    (
        0xff51,
        Key {
            qcode: "left",
            mac: 123,
        },
    ),
    (
        0xff52,
        Key {
            qcode: "up",
            mac: 126,
        },
    ),
    (
        0xff53,
        Key {
            qcode: "right",
            mac: 124,
        },
    ),
    (
        0xff54,
        Key {
            qcode: "down",
            mac: 125,
        },
    ),
    (
        0xff67,
        Key {
            qcode: "menu",
            mac: 110,
        },
    ),
    (
        0xff61,
        Key {
            qcode: "print",
            mac: 105,
        },
    ),
    (
        0xffe5,
        Key {
            qcode: "caps_lock",
            mac: 57,
        },
    ),
    (
        0xffe1,
        Key {
            qcode: "shift",
            mac: 56,
        },
    ),
    (
        0xffe3,
        Key {
            qcode: "ctrl",
            mac: 59,
        },
    ),
    (
        0xffe9,
        Key {
            qcode: "alt",
            mac: 58,
        },
    ),
    (
        0xfe03,
        Key {
            qcode: "alt_r",
            mac: 61,
        },
    ),
    // The Windows key, and the Mac's Command.
    (
        0xffeb,
        Key {
            qcode: "meta_l",
            mac: 55,
        },
    ),
    (
        0xffbe,
        Key {
            qcode: "f1",
            mac: 122,
        },
    ),
    (
        0xffbf,
        Key {
            qcode: "f2",
            mac: 120,
        },
    ),
    (0xffc0, Key { qcode: "f3", mac: 99 }),
    (
        0xffc1,
        Key {
            qcode: "f4",
            mac: 118,
        },
    ),
    (0xffc2, Key { qcode: "f5", mac: 96 }),
    (0xffc3, Key { qcode: "f6", mac: 97 }),
    (0xffc4, Key { qcode: "f7", mac: 98 }),
    (
        0xffc5,
        Key {
            qcode: "f8",
            mac: 100,
        },
    ),
    (
        0xffc6,
        Key {
            qcode: "f9",
            mac: 101,
        },
    ),
    (
        0xffc7,
        Key {
            qcode: "f10",
            mac: 109,
        },
    ),
    (
        0xffc8,
        Key {
            qcode: "f11",
            mac: 103,
        },
    ),
    (
        0xffc9,
        Key {
            qcode: "f12",
            mac: 111,
        },
    ),
];

/// The key that types `keysym`, and whether Shift is held for it.
fn find(keysym: u32) -> Option<(&'static Key, bool)> {
    if let Some((_, key)) = NAMED.iter().find(|(known, _)| *known == keysym) {
        return Some((key, false));
    }
    let character = char::from_u32(keysym).filter(char::is_ascii)?;
    if let Some((_, key)) = PLAIN.iter().find(|(known, _)| *known == character) {
        return Some((key, false));
    }
    if character.is_ascii_uppercase() {
        let lower = character.to_ascii_lowercase();
        return PLAIN
            .iter()
            .find(|(known, _)| *known == lower)
            .map(|(_, key)| (key, true));
    }
    let (_, base) = SHIFTED.iter().find(|(known, _)| *known == character)?;
    PLAIN
        .iter()
        .find(|(known, _)| known == base)
        .map(|(_, key)| (key, true))
}

/// Whether `keysym` is typed with Shift held, as a capital or a sign above a digit is.
pub(crate) fn shifted(keysym: u32) -> bool {
    find(keysym).is_some_and(|(_, shift)| shift)
}

/// The name that QEMU gives the key that types `keysym`.
pub(crate) fn qcode(keysym: u32) -> Option<&'static str> {
    find(keysym).map(|(key, _)| key.qcode)
}

/// The number that a Mac gives the key that types `keysym`.
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
pub(crate) fn mac_key(keysym: u32) -> Option<u16> {
    find(keysym).map(|(key, _)| key.mac)
}

/// Fails for text that has a character without a key on a US keyboard, before any of it is typed.
pub(crate) fn typeable(events: &[Input]) -> crate::Result<()> {
    for event in events {
        if let Input::Key { keysym, .. } = *event
            && find(keysym).is_none()
        {
            let shown = char::from_u32(keysym & 0x00ff_ffff)
                .filter(|character| !character.is_control())
                .map_or_else(
                    || format!("key {keysym:#x}"),
                    |character| format!("\"{character}\""),
                );
            return Err(crate::Error::new(
                crate::ErrorCode::Unsupported,
                format!(
                    "{shown} has no key on this machine's keyboard, which has those of a US keyboard. Use set, which hands the text to the guest, or put it on the clipboard and paste."
                ),
            ));
        }
    }
    Ok(())
}

/// How a number of pixels of the screen is placed in `0..=32767`, where QEMU's tablet counts: the
/// middle of the pixel.
pub(crate) fn tablet(pixel: u32, of: u32) -> u32 {
    let of = of.max(1);
    let middle = (u64::from(pixel.min(of - 1)) * 2 + 1) * 0x7fff / (u64::from(of) * 2);
    middle as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(keysym: u32) -> [Input; 2] {
        [
            Input::Key { keysym, down: true },
            Input::Key { keysym, down: false },
        ]
    }

    fn keys(actions: &[Action]) -> Vec<(u32, bool)> {
        actions
            .iter()
            .filter_map(|action| match action {
                Action::Key { keysym, down } => Some((*keysym, *down)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn keysyms_find_their_keys() {
        assert_eq!(qcode(0xff0d), Some("ret"));
        assert_eq!(qcode(u32::from(b'a')), Some("a"));
        assert_eq!(qcode(u32::from(b'A')), Some("a"));
        assert_eq!(qcode(u32::from(b'!')), Some("1"));
        assert_eq!(qcode(u32::from(b' ')), Some("spc"));
        assert_eq!(qcode(0xffc2), Some("f5"));
        assert_eq!(qcode(0x20ac), None);
        assert_eq!(mac_key(u32::from(b's')), Some(1));
        // Command, which keys.rs calls super.
        assert_eq!(mac_key(0xffeb), Some(55));
        assert_eq!(mac_key(0xff0d), Some(36));
        assert_eq!(mac_key(u32::from(b'?')), Some(44));
        assert!(shifted(u32::from(b'A')) && shifted(u32::from(b'?')));
        assert!(!shifted(u32::from(b'a')) && !shifted(0xff0d));
    }

    #[test]
    fn every_character_of_a_us_keyboard_has_a_key_of_its_own() {
        let mut seen = std::collections::HashSet::new();
        for character in ' '..='~' {
            let (key, _) = find(u32::from(character)).unwrap_or_else(|| panic!("{character}"));
            if !character.is_ascii_uppercase() && !SHIFTED.iter().any(|(shifted, _)| *shifted == character) {
                assert!(seen.insert(key.mac), "{character}");
            }
        }
    }

    #[test]
    fn a_capital_holds_shift_for_its_key_only() {
        let mut held = Held::default();
        let actions = translate(&press(u32::from(b'A')), &mut held);
        assert_eq!(
            keys(&actions),
            [
                (SHIFT, true),
                (u32::from(b'A'), true),
                (u32::from(b'A'), false),
                (SHIFT, false)
            ]
        );
        // With Shift held already, as in ctrl+shift+v, nothing is added.
        let mut chord = vec![Input::Key {
            keysym: SHIFT,
            down: true,
        }];
        chord.extend(press(u32::from(b'V')));
        chord.push(Input::Key {
            keysym: SHIFT,
            down: false,
        });
        let actions = translate(&chord, &mut Held::default());
        assert_eq!(keys(&actions).len(), 4);
        // A lower case letter needs none.
        assert_eq!(keys(&translate(&press(u32::from(b'a')), &mut held)).len(), 2);
    }

    #[test]
    fn buttons_and_the_wheel_follow_the_pointer() {
        let mut held = Held::default();
        let at = |buttons| Input::Pointer { x: 3, y: 4, buttons };
        let actions = translate(&[at(0), at(buttons::LEFT), at(0)], &mut held);
        assert_eq!(
            actions,
            [
                Action::Move { x: 3, y: 4 },
                Action::Move { x: 3, y: 4 },
                Action::Button {
                    button: Button::Left,
                    down: true
                },
                Action::Move { x: 3, y: 4 },
                Action::Button {
                    button: Button::Left,
                    down: false
                },
            ]
        );
        let actions = translate(
            &[at(buttons::WHEEL_DOWN), at(0), at(buttons::WHEEL_UP), at(0)],
            &mut held,
        );
        let wheels: Vec<_> = actions
            .into_iter()
            .filter(|action| matches!(action, Action::Wheel { .. }))
            .collect();
        assert_eq!(
            wheels,
            [Action::Wheel { x: 0, y: 1 }, Action::Wheel { x: 0, y: -1 }]
        );
    }

    #[test]
    fn text_with_a_character_no_key_types_is_refused_whole() {
        assert!(typeable(&press(u32::from(b'a'))).is_ok());
        let error = typeable(&press(0x0100_20ac)).unwrap_err();
        assert_eq!(error.code, crate::ErrorCode::Unsupported);
        assert!(error.message.contains('€'), "{}", error.message);
    }

    #[test]
    fn a_pixel_is_placed_in_the_middle_of_its_stretch_of_the_tablet() {
        assert_eq!(tablet(0, 1), 0x3fff);
        assert_eq!(tablet(0, 2), 0x1fff);
        assert_eq!(tablet(1, 2), 0x5fff);
        assert!(tablet(1919, 1920) < 0x8000);
        assert_eq!(tablet(5, 0), 0x3fff);
    }
}
