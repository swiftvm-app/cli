//! Working a guest's screen by what is on it: a [`Session`] looks, finds what a target means,
//! clicks, gives the keyboard, sets a field, and waits.
//!
//! What the last look numbered is kept between commands, in the runtime folder, so that `look`
//! and `click 12` can be two commands. It is the machine's own: another machine has its own
//! numbers.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use proto::agent::{Act, Do, Elements, Job, Trust};
use proto::desktop::{Tree, Trusted};
use serde::{Deserialize, Serialize};

use crate::elements::{
    Entry, Found, Located, Look, LookOptions, OcrLine, Reading, Rect, Scope, Screen, Source, Target, Wait,
    Waited,
};
use crate::{Button, Direction, Error, ErrorCode, GuestOs, Host, Picture, Result, ocr};

/// A screen that was worked this recently may still be moving, and is waited for before it is read.
const RECENTLY: Duration = Duration::from_secs(3);
/// How long it is waited for, and how still it must be.
const PATIENCE: Duration = Duration::from_secs(1);
const QUIET: Duration = Duration::from_millis(120);

/// What is kept of a machine between commands.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Kept {
    look: Look,
    /// When the screen was last worked, in milliseconds since 1970.
    acted: Option<u64>,
    /// The part that `focus` last gave the keyboard to, as the guest names it, and when. Only a
    /// hint to the guest, which is asked what has the keyboard: a menu bar item can't have it.
    #[serde(default)]
    focused: Option<(String, u64)>,
}

/// Whether an element is one that a person types into, which is what `set` falls back to where
/// the guest's own way doesn't take the text.
fn is_field(entry: &Entry) -> bool {
    entry.role == "textfield" && !entry.states.iter().any(|state| state == "disabled")
}

/// The part that `focus` gave the keyboard to, if that was not long ago.
fn fresh(focused: Option<(String, u64)>, now: u64) -> Option<String> {
    focused
        .filter(|(_, at)| now.saturating_sub(*at) < FOCUS_KEPT.as_millis() as u64)
        .map(|(key, _)| key)
}

/// What to say where a field that was typed into holds something else than the text, which is
/// compared as the look shows both: on one line, as a look is long enough to hold it.
fn unkept(held: &str, text: &str) -> Option<Error> {
    let shown =
        |text: &str| crate::elements::shown_line(&text.replace("\r\n", "\n").replace('\r', "\n"), 240);
    (shown(held) != shown(text)).then(|| {
        Error::new(
            ErrorCode::Guest,
            format!(
                "The field was typed into, and holds “{}” instead of what was asked for.",
                crate::elements::shown_line(held, 60)
            ),
        )
    })
}

/// How long a part that was given the keyboard is still the one a Return is meant for.
const FOCUS_KEPT: Duration = Duration::from_secs(20);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// A look as the command shows it.
#[derive(Debug, Clone)]
pub struct Looked {
    pub found: Found,
    /// The screen in points, and how many pixels make a point.
    pub screen: Screen,
    /// With the picture, when it was asked for.
    pub picture: Option<Picture>,
}

/// What a command did to an element, or to a place.
#[derive(Debug, Clone)]
pub struct Acted {
    pub number: Option<u32>,
    pub entry: Option<Entry>,
    /// Where it happened, in points: where it was clicked, or what was moved to.
    pub place: Option<(f64, f64)>,
    /// Something to say of what was done, as that it couldn't be confirmed.
    pub note: Option<String>,
}

impl Acted {
    fn of(located: &Located) -> Self {
        Self {
            number: located.number,
            entry: located.entry.clone(),
            place: located.place,
            note: None,
        }
    }
}

/// How `Look` reads a machine.
struct Link<'a> {
    host: &'a Host,
    name: String,
    user: String,
    acted: Option<u64>,
    focused: Option<(String, u64)>,
}

impl Link<'_> {
    fn was_acted_on(&self) -> bool {
        self.acted
            .is_some_and(|at| now_ms().saturating_sub(at) < RECENTLY.as_millis() as u64)
    }

    fn job(&self, job: Job) -> Result<Vec<u8>> {
        self.host.desktop_job(&self.name, &job)
    }
}

impl Source for Link<'_> {
    fn screen(&mut self) -> Result<Screen> {
        let size = self.host.screen_size(&self.name)?;
        Ok(Screen {
            width: size.width,
            height: size.height,
            scale: size.scale,
        })
    }

    fn settle(&mut self) -> Result<()> {
        if self.was_acted_on() {
            self.host.settle_screen(&self.name, QUIET, PATIENCE)?;
        }
        Ok(())
    }

    fn read(&mut self, scope: Scope, app: Option<&str>) -> Result<Reading> {
        let job = Job::Elements(Elements {
            user: self.user.clone(),
            app: app.map(str::to_string),
            front: scope == Scope::Front,
        });
        match self.job(job) {
            Ok(said) => serde_json::from_slice::<Tree>(&said)
                .map(|tree| Reading {
                    tree: Some(tree),
                    problem: None,
                })
                .map_err(|error| {
                    Error::new(
                        ErrorCode::Protocol,
                        format!("The guest's answer about its screen couldn't be read: {error}."),
                    )
                }),
            // What the guest can't say, its pixels may: it is a note, and no failure.
            Err(error)
                if matches!(
                    error.code,
                    ErrorCode::Guest | ErrorCode::Unsupported | ErrorCode::TimedOut
                ) =>
            {
                Ok(Reading {
                    tree: None,
                    problem: Some(error.message),
                })
            }
            Err(error) => Err(error),
        }
    }

    fn sample(&mut self) -> Result<Option<u64>> {
        match self.host.screenshot(&self.name) {
            Ok(picture) => {
                // FNV-1a: the same pixels, the same number.
                let mut hash = 0xcbf29ce484222325u64;
                for byte in &picture.png {
                    hash = (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
                }
                Ok(Some(hash))
            }
            // A guest that is restarting has no picture for a while, and it comes back by itself.
            Err(error) if matches!(error.code, ErrorCode::Engine | ErrorCode::Io | ErrorCode::Guest) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn ocr(&mut self, area: Option<Rect>) -> Option<Vec<OcrLine>> {
        let picture = self.host.screenshot(&self.name).ok()?;
        let mut lines = ocr::lines(&picture)?;
        if let Some(area) = area {
            lines.retain(|line| {
                let (x, y) = line.frame.middle();
                (area.x as f64..=(area.x + area.width) as f64).contains(&x)
                    && (area.y as f64..=(area.y + area.height) as f64).contains(&y)
            });
        }
        Some(lines)
    }
}

/// A machine's screen, as commands work it.
pub struct Session<'a> {
    link: Link<'a>,
    look: Look,
    file: PathBuf,
}

impl Host {
    /// Starts working the screen of the machine called `name`. Fails if there is no such machine
    /// or it isn't running.
    pub fn session(&self, name: &str) -> Result<Session<'_>> {
        let directory = self.store().find(name)?;
        let config = crate::Config::load(&directory)?;
        let identity = fs::metadata(&directory).map_or(0, |metadata| metadata.ino());
        let file = crate::runtime_directory()?.join(format!(
            "look-{}-{identity}.json",
            directory
                .file_name()
                .map_or_else(|| name.to_string(), |name| name.to_string_lossy().into_owned())
        ));
        let kept: Kept = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        // Looking asks the machine's process, which fails if there isn't one.
        self.screen_size(name)?;
        Ok(Session {
            link: Link {
                host: self,
                name: name.to_string(),
                user: config.user,
                acted: kept.acted,
                focused: kept.focused,
            },
            look: kept.look,
            file,
        })
    }
}

impl Session<'_> {
    /// What is kept, written down. Done by each command that changes it.
    pub fn save(&self) {
        let kept = Kept {
            look: self.look.clone(),
            acted: self.link.acted,
            focused: self.link.focused.clone(),
        };
        if let Ok(bytes) = serde_json::to_vec(&kept) {
            // Kept for the commands that follow: not being able to is no failure of this one. It
            // is written beside the file and moved over it, so that a command that starts while
            // another writes reads one whole state or the other.
            let new = self.file.with_extension(format!("{}.new", std::process::id()));
            if fs::write(&new, bytes).is_ok() && fs::rename(&new, &self.file).is_err() {
                _ = fs::remove_file(&new);
            }
        }
    }

    /// Notes that something was done to the screen, which a look that follows waits out.
    pub fn acted(&mut self) {
        self.link.acted = Some(now_ms());
        // Whatever is done moves the keyboard on from what had been given it.
        self.link.focused = None;
        self.save();
    }

    /// What is on the screen now, numbered. `picture` brings a picture of the screen with it.
    pub fn look(&mut self, options: &LookOptions, picture: bool) -> Result<Looked> {
        let found = self.look.look(&mut self.link, options)?;
        let screen = self.link.screen()?;
        let picture = if picture {
            Some(self.link.host.screenshot(&self.link.name)?)
        } else {
            None
        };
        self.save();
        Ok(Looked {
            found,
            screen,
            picture,
        })
    }

    /// Where `target` is now, and what it is.
    pub fn locate(&mut self, target: &Target) -> Result<Located> {
        let located = self.look.locate(&mut self.link, target);
        self.save();
        located
    }

    fn place_of(&self, located: &Located) -> Result<(f64, f64)> {
        located.place.ok_or_else(|| {
            let what = located.entry.as_ref().map_or(String::new(), |entry| {
                format!(" {} “{}”", entry.role, entry.label().unwrap_or(""))
            });
            Error::new(
                ErrorCode::Guest,
                format!(
                    "The{what} is on the screen, but the guest doesn't say where. Point at a place with x y."
                ),
            )
        })
    }

    pub fn click(&mut self, target: &Target, button: Button, count: u32) -> Result<Acted> {
        let located = self.locate(target)?;
        let (x, y) = self.place_of(&located)?;
        self.link.host.click(&self.link.name, x, y, button, count)?;
        self.acted();
        Ok(Acted::of(&located))
    }

    pub fn move_to(&mut self, target: &Target) -> Result<Acted> {
        let located = self.locate(target)?;
        let (x, y) = self.place_of(&located)?;
        self.link.host.move_pointer(&self.link.name, x, y)?;
        self.acted();
        Ok(Acted::of(&located))
    }

    pub fn drag(&mut self, from: &Target, to: &Target, button: Button) -> Result<(Acted, Acted)> {
        let start = self.locate(from)?;
        let from_place = self.place_of(&start)?;
        // Where it ends is found before anything is held down: a target that isn't there fails
        // without a button pressed.
        let end = self.locate(to)?;
        let to_place = self.place_of(&end)?;
        self.link
            .host
            .drag(&self.link.name, from_place, to_place, button)?;
        self.acted();
        Ok((Acted::of(&start), Acted::of(&end)))
    }

    pub fn scroll(&mut self, at: Option<&Target>, direction: Direction, notches: u32) -> Result<Acted> {
        let located = match at {
            Some(target) => Some(self.locate(target)?),
            None => None,
        };
        let place = match &located {
            Some(located) => Some(self.place_of(located)?),
            None => None,
        };
        self.link
            .host
            .scroll(&self.link.name, place, direction, notches)?;
        self.acted();
        Ok(located.as_ref().map_or(
            Acted {
                number: None,
                entry: None,
                place: None,
                note: None,
            },
            Acted::of,
        ))
    }

    /// Gives the keyboard to what `target` is: through the guest's accessibility where it can,
    /// and by a click on it where it can't.
    pub fn focus(&mut self, target: &Target) -> Result<Acted> {
        let located = self.locate(target)?;
        if let Some(key) = located.entry.as_ref().and_then(|entry| entry.key.clone()) {
            match self.link.job(Job::Act(Act {
                user: self.link.user.clone(),
                key,
                action: Do::Focus,
                text: None,
            })) {
                Ok(_) => {
                    self.acted();
                    self.link.focused = located
                        .entry
                        .as_ref()
                        .and_then(|entry| entry.key.clone())
                        .map(|key| (key, now_ms()));
                    self.save();
                    return Ok(Acted::of(&located));
                }
                // Not every part can be given the keyboard that way: a click on it does.
                Err(error) if error.code == ErrorCode::Guest && located.place.is_some() => {}
                Err(error) => return Err(error),
            }
        }
        let (x, y) = self.place_of(&located)?;
        self.link.host.click(&self.link.name, x, y, Button::Left, 1)?;
        self.acted();
        Ok(Acted::of(&located))
    }

    /// Replaces what the field `target` is holds with `text`: through the guest's accessibility
    /// where the field takes a value, and as a person would where it doesn't, by giving it the
    /// keyboard, selecting what is in it and typing over that. Either way, it reads the field
    /// again, and says if it doesn't hold what was asked for.
    pub fn set(&mut self, target: &Target, text: &str) -> Result<Acted> {
        let located = self.locate(target)?;
        let Some(entry) = located.entry.as_ref() else {
            return Err(Error::new(
                ErrorCode::NotFound,
                "That was read off the screen's pixels, and nothing in the guest tells what it is, so there is no field to set: click on it and type instead.",
            ));
        };
        let Some(key) = entry.key.clone() else {
            return Err(Error::new(
                ErrorCode::NotFound,
                "That was read off the screen's pixels, and nothing in the guest tells what it is, so there is no field to set: click on it and type instead.",
            ));
        };
        // Only a field is typed into: a button or a link that takes no text must not be pressed
        // and then written over what is selected.
        let field = is_field(entry);
        let secret = entry.states.iter().any(|state| state == "secure");
        let had_value = entry.value.is_some();
        match self.link.job(Job::Act(Act {
            user: self.link.user.clone(),
            key,
            action: Do::Set,
            text: Some(text.to_string()),
        })) {
            Ok(_) => {
                self.acted();
                return Ok(Acted::of(&located));
            }
            // It doesn't take a value that way: a person would type it.
            Err(error) if error.code == ErrorCode::Unsupported && located.place.is_some() && field => {}
            Err(error) => return Err(error),
        }
        self.focus(target)?;
        let chord = match self.link.host.machine(&self.link.name)?.os {
            GuestOs::Macos => "cmd+a",
            _ => "ctrl+a",
        };
        self.link.host.press_keys(&self.link.name, &[chord.to_string()])?;
        if text.is_empty() {
            self.link
                .host
                .press_keys(&self.link.name, &["Delete".to_string()])?;
        } else {
            self.link.host.type_text(&self.link.name, text)?;
        }
        self.acted();
        // Confirmed by reading it again, where it says what it holds: not a password's, which
        // says dots, and not where it can't be found again, which doesn't undo what was typed.
        let mut acted = Acted::of(&located);
        if let Some(number) = located.number
            && !secret
            && text.chars().count() < 150
        {
            std::thread::sleep(Duration::from_millis(400));
            if let Ok(again) = self.locate(&Target::Number(number))
                && let Some(entry) = again.entry.as_ref()
                && entry.role == "textfield"
                && !entry.states.iter().any(|state| state == "secure")
            {
                if entry.value.is_none() && !had_value && !text.is_empty() {
                    // A field that has never said what it holds doesn't say now either.
                    acted.note = Some("It was typed into, but the field doesn't say what it holds, so that couldn't be read back.".into());
                } else if let Some(error) = unkept(entry.value.as_deref().unwrap_or_default(), text) {
                    return Err(error);
                }
            } else {
                acted.note = Some(
                    "It was typed into, but the field couldn't be found again to read back what it holds."
                        .into(),
                );
            }
        }
        Ok(acted)
    }

    /// What a Return does on a Mac for the part that `focus` has just given the keyboard to, when
    /// that is a pop-up button, a menu button or a menu bar item: it opens the menu, which the
    /// guest's agent does, as macOS opens none for a Return. It is only for the first Return
    /// after `focus`, and nothing else done since: the hint that `focus` left is gone with
    /// the next thing done, and with this. `true` if the menu was opened, and then no key is to be
    /// pressed; `false` where the guest isn't a Mac, there is no such hint, or the agent says
    /// that the part has no menu to open or one is open already, and the key is.
    pub fn show_menu(&mut self) -> Result<bool> {
        if self.link.host.machine(&self.link.name)?.os != GuestOs::Macos {
            return Ok(false);
        }
        let Some(key) = fresh(self.link.focused.take(), now_ms()) else {
            return Ok(false);
        };
        self.save();
        match self.link.job(Job::Act(Act {
            user: self.link.user.clone(),
            key,
            action: Do::ShowMenu,
            text: None,
        })) {
            Ok(_) => {
                self.acted();
                Ok(true)
            }
            // Not one that has a menu, or an agent that doesn't know to ask: a person's key.
            Err(_) => Ok(false),
        }
    }

    /// Waits for `wait`, `timeout` at most.
    pub fn until(&mut self, wait: &Wait, timeout: Duration) -> Result<Waited> {
        let waited = self.look.until(&mut self.link, wait, timeout);
        self.save();
        waited
    }

    /// Whether the guest lets its agent read and work the desktop, and where it stands.
    pub fn trust(&self, prompt: bool) -> Result<Trusted> {
        let said = self.link.job(Job::Trust(Trust {
            user: self.link.user.clone(),
            prompt,
        }))?;
        serde_json::from_slice(&said).map_err(|error| {
            Error::new(
                ErrorCode::Protocol,
                format!("The guest's answer couldn't be read: {error}."),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(role: &str, states: &[&str]) -> Entry {
        Entry {
            application: "App".into(),
            role: role.into(),
            name: Some("Thing".into()),
            value: None,
            states: states.iter().map(|state| state.to_string()).collect(),
            frame: None,
            key: Some("k".into()),
            identifier: None,
            depth: 0,
            holder: None,
        }
    }

    #[test]
    fn a_focus_is_the_hint_for_a_return_only_while_it_is_fresh() {
        assert_eq!(fresh(Some(("k".into(), 1_000)), 2_000).as_deref(), Some("k"));
        assert_eq!(fresh(Some(("k".into(), 1_000)), 1_000 + 21_000), None);
        assert_eq!(fresh(None, 5), None);
    }

    #[test]
    fn only_a_field_that_can_be_written_in_is_typed_into() {
        assert!(is_field(&entry("textfield", &[])));
        assert!(is_field(&entry("textfield", &["focused", "secure"])));
        assert!(!is_field(&entry("textfield", &["disabled"])));
        for role in [
            "button", "link", "menuitem", "combobox", "checkbox", "text", "toggle",
        ] {
            assert!(!is_field(&entry(role, &[])), "{role}");
        }
    }

    #[test]
    fn a_field_is_read_back_as_a_look_shows_it() {
        assert!(unkept("one\ntwo", "one\r\ntwo").is_none());
        assert!(unkept("  padded ", "padded").is_none());
        assert!(unkept("", "").is_none());
        assert!(unkept("old", "new").is_some());
        assert!(unkept("", "new").is_some());
    }
}
