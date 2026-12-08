//! What is on a guest's screen as a numbered list, and what a target such as `12`, `Save` or
//! `#settings-save` means in it.
//!
//! The guest's agent says what the parts of its desktop are ([`proto::desktop::Tree`]), in the
//! words of its own system. Here they become one list that reads the same for every guest:
//! the same few roles, a place in points, and a number that stays with an element from one look
//! to the next. Nothing here knows of a machine: what is read comes from a [`Source`], and the
//! last look is a value that is kept between commands ([`Look`]).

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use proto::desktop::{Part, Tree};
use serde::{Deserialize, Serialize};

use crate::{Error, ErrorCode, Result};

/// A rectangle of the screen in points: left, top, width and height.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rect {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

impl Rect {
    pub fn new(x: i64, y: i64, width: i64, height: i64) -> Self {
        Self { x, y, width, height }
    }

    fn from_bounds(bounds: [i64; 4]) -> Option<Self> {
        // The guest can say anything: what no display could have is no place at all.
        let [x, y, width, height] = bounds;
        (bounds.iter().all(|number| number.abs() <= LARGEST_COORDINATE) && width >= 0 && height >= 0)
            .then_some(Self { x, y, width, height })
    }

    fn intersects(&self, other: &Rect) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }

    fn contains(&self, inner: &Rect) -> bool {
        self.x <= inner.x
            && self.y <= inner.y
            && inner.x + inner.width <= self.x + self.width
            && inner.y + inner.height <= self.y + self.height
    }

    /// The middle, as a point.
    pub fn middle(&self) -> (f64, f64) {
        (
            self.x as f64 + self.width as f64 / 2.0,
            self.y as f64 + self.height as f64 / 2.0,
        )
    }

    fn area(&self) -> i64 {
        self.width * self.height
    }
}

/// More than any display has, and little enough to count with.
const LARGEST_COORDINATE: i64 = 1 << 20;

/// What is shown of an application's parts at most, without `--all`.
pub const LONGEST_LIST: usize = 150;

/// One thing on the screen, as far as the last look knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub application: String,
    /// The same on every system: see [`role_shown`]. `ocr` for what was read off the pixels.
    pub role: String,
    pub name: Option<String>,
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    pub frame: Option<Rect>,
    /// What the guest's agent finds it by. `None` for what was read off the pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// What its author calls it, unchanged for exact matching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    #[serde(default)]
    pub depth: u32,
    /// What the nearest named thing that holds it calls itself, other than its window, whose
    /// title comes and goes: it tells apart the Delete buttons of two rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
}

impl Entry {
    /// What says that an element in one look is the same one in the next: what it is and what it
    /// is called, and not what it holds or where it is.
    fn identity(&self) -> String {
        format!(
            "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
            self.application,
            self.holder.as_deref().unwrap_or(""),
            self.role,
            self.name.as_deref().unwrap_or(""),
            self.identifier.as_deref().unwrap_or("")
        )
    }

    /// Whether `text` is what it says, or at least in it. Goes by letters and digits, as reading
    /// pixels gets those right, unless the text has none of those.
    fn says(&self, text: &str, exactly: bool) -> bool {
        let wanted = text.to_lowercase();
        let wanted_letters = letters(text);
        [&self.name, &self.value].into_iter().flatten().any(|said| {
            let lowered = said.to_lowercase();
            let said_letters = letters(said);
            if exactly {
                lowered == wanted || (!wanted_letters.is_empty() && said_letters == wanted_letters)
            } else {
                lowered.contains(&wanted)
                    || (!wanted_letters.is_empty() && said_letters.contains(&wanted_letters))
            }
        })
    }

    fn is_interactive(&self) -> bool {
        INTERACTIVE.contains(&self.role.as_str())
    }

    /// Whether it shows as `other` does. What the agent knows it by changes with every reading.
    fn looks_like(&self, other: &Entry) -> bool {
        self.role == other.role
            && self.name == other.name
            && self.value == other.value
            && self.states == other.states
            && self.frame == other.frame
            && self.identifier == other.identifier
    }

    /// What is said of it, to be shown: the name, or the value where it has no name.
    pub fn label(&self) -> Option<&str> {
        self.name
            .as_deref()
            .filter(|name| !name.is_empty())
            .or(self.value.as_deref().filter(|value| !value.is_empty()))
    }
}

/// The letters and digits of a text, which is what reading a picture gets right: a hyphen comes
/// out as any of three dashes.
pub fn letters(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|character| character.is_alphanumeric())
        .collect()
}

/// A text of the guest's, made fit to show: one line without control characters, which a terminal
/// takes for orders, or characters that turn the direction of the text around, and no longer than
/// `limit` characters.
pub fn shown_line(text: &str, limit: usize) -> String {
    let mut line: String = text
        .chars()
        .map(|character| if character.is_whitespace() { ' ' } else { character })
        .filter(|character| {
            !character.is_control()
                && !matches!(character, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    line = line.trim().to_string();
    if line.chars().count() > limit {
        line = line.chars().take(limit.saturating_sub(1)).collect::<String>() + "…";
    }
    line
}

/// What the guests' systems call the parts of a screen, in the few words a look uses on every
/// system.
const ROLE_NAMES: &[(&str, &str)] = &[
    // Text
    ("statictext", "text"),
    ("label", "text"),
    ("text", "text"),
    ("paragraph", "text"),
    ("heading", "heading"),
    ("caption", "text"),
    ("description", "text"),
    ("headeritem", "text"),
    // Fields
    ("textfield", "textfield"),
    ("textarea", "textfield"),
    ("entry", "textfield"),
    ("edit", "textfield"),
    ("passwordtext", "textfield"),
    ("searchfield", "textfield"),
    ("terminal", "textfield"),
    ("securetextfield", "textfield"),
    ("spinbutton", "textfield"),
    ("document", "textfield"),
    // Buttons and their like
    ("button", "button"),
    ("pushbutton", "button"),
    ("splitbutton", "button"),
    ("togglebutton", "toggle"),
    ("toggle", "toggle"),
    ("checkbox", "checkbox"),
    ("checkmenuitem", "menuitem"),
    ("radiobutton", "radio"),
    ("radiomenuitem", "menuitem"),
    ("switch", "toggle"),
    ("link", "link"),
    ("hyperlink", "link"),
    ("combobox", "combobox"),
    ("popupbutton", "combobox"),
    ("menubutton", "button"),
    ("slider", "slider"),
    ("incrementor", "slider"),
    ("colorwell", "button"),
    ("disclosuretriangle", "button"),
    // Menus and lists
    ("menuitem", "menuitem"),
    ("menu", "menu"),
    ("menubaritem", "menu"),
    ("pagetab", "tab"),
    ("tabitem", "tab"),
    ("dockitem", "dockitem"),
    ("listitem", "item"),
    ("row", "item"),
    ("treeitem", "item"),
    ("tablerow", "item"),
    ("cell", "item"),
    ("tablecell", "item"),
    ("dataitem", "item"),
    ("icon", "image"),
    ("image", "image"),
    ("progressbar", "progress"),
    ("progressindicator", "progress"),
    // Windows
    ("window", "window"),
    ("frame", "window"),
    ("dialog", "dialog"),
    ("alert", "dialog"),
    ("sheet", "dialog"),
    ("filechooser", "dialog"),
];

/// What only holds other things. It shows if it has a name, as a `group`.
const CONTAINERS: &[&str] = &[
    "application",
    "group",
    "panel",
    "pane",
    "filler",
    "scrollarea",
    "scrollpane",
    "viewport",
    "layeredpane",
    "splitgroup",
    "splitpane",
    "splitter",
    "toolbar",
    "custom",
    "section",
    "htmlcontainer",
    "documentweb",
    "documentframe",
    "list",
    "listbox",
    "outline",
    "tree",
    "treetable",
    "table",
    "datagrid",
    "pagetablist",
    "tabgroup",
    "tab",
    "menubar",
    "menu",
    "statusbar",
    "unknown",
    "titlebar",
    "webarea",
    "rootpane",
    "glasspane",
    "internalframe",
    "desktopframe",
    "desktoppane",
    "autocomplete",
    "form",
    "landmark",
    "article",
    "browser",
    "header",
    "pane",
    "window",
];

/// What is left out with all it holds, except parts explicitly named by their author.
const SKIPPED: &[&str] = &[
    "scrollbar",
    "ruler",
    "separator",
    "grip",
    "thumb",
    "valueindicator",
    "growarea",
    "matte",
    "layoutarea",
    "layoutitem",
];

/// What takes a click or the keyboard, and is worth showing even if it has no name.
const INTERACTIVE: &[&str] = &[
    "button",
    "toggle",
    "checkbox",
    "radio",
    "link",
    "textfield",
    "combobox",
    "slider",
    "tab",
    "menuitem",
    "menu",
];

fn folded(role: &str) -> String {
    // What macOS says begins with AX, which is no part of the word.
    let role = role.strip_prefix("AX").unwrap_or(role);
    role.to_lowercase()
        .chars()
        .filter(|character| character.is_alphabetic())
        .collect()
}

/// The word for a system's `role`, and `None` for what only holds other things.
pub fn role_shown(role: &str) -> Option<String> {
    let role = folded(role);
    if let Some((_, name)) = ROLE_NAMES.iter().find(|(known, _)| *known == role) {
        return Some((*name).to_string());
    }
    (!CONTAINERS.contains(&role.as_str())).then_some(role)
}

fn is_skipped(role: &str) -> bool {
    SKIPPED.contains(&folded(role).as_str())
}

fn is_window(role: &str) -> bool {
    matches!(role_shown(role).as_deref(), Some("window" | "dialog"))
}

/// The desktop's own: they are always there, and not what anyone is working in. A window
/// manager or a panel may say that it is the application in front, when nothing else is.
const SHELLS: &[&str] = &[
    "dock",
    "gnome-shell",
    "gjs",
    "plasmashell",
    "xfce4-panel",
    "xfce4-session",
    "xfce4-notifyd",
    "xfce4-screensaver",
    "xfce4-power-manager",
    "xfwm4",
    "xfsettingsd",
    "xfdesktop",
    "wrapper-2.0",
    "polkit-mate-authentication-agent-1",
    "nm-applet",
    "evolution-alarm-notify",
    "cinnamon",
    "mutter",
    "kwin_x11",
    "kwin_wayland",
    "taskbar",
    "desktop",
    "explorer",
    "systemuiserver",
    "control center",
    "controlcenter",
    "notification center",
    "windowmanager",
    "loginwindow",
    "spotlight",
    "shellhost",
    "searchhost",
    "startmenuexperiencehost",
];

fn lower(name: &Option<String>) -> String {
    name.as_deref().unwrap_or("").to_lowercase()
}

/// A tree of what is on the screen, as the guest's agent tells it, made into the list that a
/// look is.
pub struct Desktop<'a> {
    tree: &'a Tree,
}

impl<'a> Desktop<'a> {
    pub fn new(tree: &'a Tree) -> Self {
        Self { tree }
    }

    fn is_active(part: &Part) -> bool {
        part.states.iter().any(|state| state == "active")
            || part
                .children
                .iter()
                .any(|child| child.states.iter().any(|state| state == "active"))
    }

    fn is_shell(part: &Part) -> bool {
        SHELLS.contains(&lower(&part.name).as_str())
    }

    fn has_windows(part: &Part) -> bool {
        part.children.iter().any(|child| is_window(&child.role))
    }

    /// The application that is in front.
    fn front(&self) -> Option<&'a Part> {
        let applications = &self.tree.applications;
        applications
            .iter()
            .find(|part| Self::is_active(part) && !Self::is_shell(part))
            .or_else(|| {
                applications
                    .iter()
                    .find(|part| !Self::is_shell(part) && Self::has_windows(part))
            })
            .or_else(|| applications.iter().find(|part| Self::is_active(part)))
            .or_else(|| applications.first())
    }

    fn shown_name(name: &Option<String>) -> Option<String> {
        name.as_deref()
            .map(|name| shown_line(name, 80))
            .filter(|name| !name.is_empty())
    }

    /// The names of the applications, the one in front first.
    pub fn application_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for name in self
            .tree
            .applications
            .iter()
            .filter_map(|part| Self::shown_name(&part.name))
        {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        match self.front_name() {
            Some(front) => {
                let rest = names.iter().filter(|name| **name != front).cloned();
                std::iter::once(front.clone()).chain(rest).collect()
            }
            None => names,
        }
    }

    pub fn front_name(&self) -> Option<String> {
        self.front().and_then(|part| Self::shown_name(&part.name))
    }

    /// What to show: every application, those with `named` in their name, or the one in front.
    pub fn entries(&self, screen: Rect, all: bool, named: Option<&str>) -> Vec<Entry> {
        let every = || self.tree.applications.iter().collect::<Vec<_>>();
        if let Some(named) = named {
            let named = named.to_lowercase();
            let chosen = self
                .tree
                .applications
                .iter()
                .filter(|part| lower(&part.name).contains(&named))
                .collect();
            return Self::collect(chosen, screen);
        }
        if all {
            return Self::collect(every(), screen);
        }
        let in_front = Self::collect(self.front().into_iter().collect(), screen);
        if in_front.is_empty() {
            // With nothing in front, the desktop's own is what there is: a panel, a dock.
            return Self::collect(every(), screen);
        }
        in_front
    }

    fn collect(chosen: Vec<&Part>, screen: Rect) -> Vec<Entry> {
        let mut entries = Vec::new();
        for application in chosen {
            let name = Self::shown_name(&application.name).unwrap_or_default();
            // Under Wayland an application isn't told where its parts are. Where it is told, a
            // part that has no place isn't on the screen: a menu that is closed.
            let requires_place = Self::has_places(application);
            for child in &application.children {
                Self::add(child, &name, None, 0, requires_place, screen, false, &mut entries);
            }
        }
        entries
    }

    fn has_places(part: &Part) -> bool {
        part.children.iter().any(|child| {
            (!is_window(&child.role) && child.bounds.and_then(Rect::from_bounds).is_some())
                || Self::has_places(child)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn add(
        part: &Part,
        application: &str,
        holder: Option<&str>,
        depth: u32,
        requires_place: bool,
        screen: Rect,
        identifiers_only: bool,
        entries: &mut Vec<Entry>,
    ) {
        let identifiers_only = identifiers_only || is_skipped(&part.role);
        let frame = part.bounds.and_then(Rect::from_bounds);
        // A closed menu has no place, and neither has anything in it.
        if requires_place
            && frame.is_none()
            && !is_window(&part.role)
            && part.role.to_lowercase().contains("menu")
        {
            return;
        }
        let mut child_depth = depth;
        let mut child_holder = holder.map(str::to_string);
        let is_on_screen = match frame {
            Some(frame) => frame.width >= 4 && frame.height >= 4 && frame.intersects(&screen),
            None => !requires_place,
        };
        if is_on_screen
            && (!identifiers_only || part.identifier.as_deref().is_some_and(|id| !id.is_empty()))
            && let Some(mut entry) = Self::entry(part, application, frame, depth)
        {
            entry.holder = holder.map(str::to_string);
            // What a button says is often said a second time by the text inside it.
            let repeats_holder = entries.last().is_some_and(|held| {
                entry.identifier.is_none()
                    && held.depth < depth
                    && entry.role == "text"
                    && held.name == entry.name
                    && match (held.frame, frame) {
                        (Some(held), Some(frame)) => held.intersects(&frame),
                        _ => true,
                    }
            });
            // A window may be told twice: by itself, and in the application it belongs to. Two parts
            // that say the same in the same place are one.
            let told = if frame.is_some() {
                entries.iter().position(|told| {
                    told.role == entry.role
                        && told.identifier == entry.identifier
                        && told.name == entry.name
                        && told.frame == entry.frame
                })
            } else {
                None
            };
            if let Some(told) = told {
                // What the second says that the first doesn't, the first has.
                if entries[told].value.is_none() {
                    entries[told].value = entry.value.clone();
                }
            }
            let is_told = told.is_some();
            if !repeats_holder && !is_told {
                child_depth = depth + 1;
                if entry.name.is_some() && !is_window(&part.role) {
                    child_holder = entry.name.clone();
                }
                entries.push(entry);
            }
        }
        for child in &part.children {
            Self::add(
                child,
                application,
                child_holder.as_deref(),
                child_depth,
                requires_place,
                screen,
                identifiers_only,
                entries,
            );
        }
    }

    const SHOWN_STATES: &'static [&'static str] = &[
        "focused", "selected", "checked", "disabled", "expanded", "pressed", "secure",
    ];

    fn entry(part: &Part, application: &str, frame: Option<Rect>, depth: u32) -> Option<Entry> {
        let present = |text: &str, limit| Some(shown_line(text, limit)).filter(|line| !line.is_empty());
        let name = part
            .name
            .as_deref()
            .or(part.description.as_deref())
            .and_then(|name| present(name, 120));
        let mut value = part.value.as_deref().and_then(|value| present(value, 240));
        let same_as_name = value.is_some() && value == name;
        let mut states: Vec<String> = part
            .states
            .iter()
            .filter(|state| Self::SHOWN_STATES.contains(&state.as_str()))
            .cloned()
            .collect();
        let shown = role_shown(&part.role);
        // A Linux text box is called text like any label, and only says that it can be written in.
        let is_editable = part.states.iter().any(|state| state == "editable");
        let identifier = part.identifier.clone().filter(|id| !id.is_empty());
        let role = if let Some(shown) = shown {
            let role = if shown == "text" && is_editable {
                "textfield".to_string()
            } else {
                shown
            };
            // macOS says how a box or a radio button stands as a number.
            if matches!(role.as_str(), "checkbox" | "radio" | "toggle")
                && matches!(value.as_deref(), Some("0" | "1"))
            {
                if value.as_deref() == Some("1") && !states.iter().any(|state| state == "checked") {
                    states.push("checked".into());
                }
                value = None;
            }
            role
        } else if name.is_some() || identifier.is_some() {
            "group".to_string()
        } else {
            return None;
        };
        // What a field holds is kept when it is what the field is called too, to read it back.
        if same_as_name && role != "textfield" {
            value = None;
        }
        // Nameless parts are only worth a line if they can be used.
        let worth =
            name.is_some() || value.is_some() || identifier.is_some() || INTERACTIVE.contains(&role.as_str());
        worth.then(|| Entry {
            application: application.to_string(),
            role,
            name,
            value,
            states,
            frame,
            key: Some(part.id.clone()).filter(|key| !key.is_empty()),
            identifier,
            depth,
            holder: None,
        })
    }

    pub fn is_truncated(&self) -> bool {
        self.tree.truncated
    }
}

/// A line of text that was read off the screen's pixels, in points.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrLine {
    pub text: String,
    pub frame: Rect,
}

/// Puts what was read off a screen's pixels together with what its accessibility said: what only
/// the pixels know is added, and what has no place of its own gets the one the pixels show.
pub fn merge_ocr(lines: &[OcrLine], entries: &[Entry]) -> Vec<Entry> {
    let mut result = entries.to_vec();
    for line in lines {
        let text = shown_line(&line.text, 200);
        let seen = letters(&text);
        if seen.is_empty() {
            continue;
        }
        let middle = line.frame.middle();
        let is_known = result.iter().any(|entry| {
            let Some(frame) = entry.frame else { return false };
            let inside = (frame.x as f64..=(frame.x + frame.width) as f64).contains(&middle.0)
                && (frame.y as f64..=(frame.y + frame.height) as f64).contains(&middle.1);
            inside
                && [&entry.name, &entry.value].into_iter().flatten().any(|said| {
                    let said = letters(said);
                    said.contains(&seen) || (!said.is_empty() && seen.contains(&said))
                })
        });
        if is_known {
            continue;
        }
        if let Some(placeless) = result
            .iter()
            .position(|entry| entry.frame.is_none() && letters(entry.name.as_deref().unwrap_or("")) == seen)
        {
            result[placeless].frame = Some(line.frame);
            continue;
        }
        result.push(Entry {
            application: String::new(),
            role: "ocr".into(),
            name: Some(text),
            value: None,
            states: Vec::new(),
            frame: Some(line.frame),
            key: None,
            identifier: None,
            depth: 0,
            holder: None,
        });
    }
    result
}

/// What a command points at.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// A place in points.
    Point(f64, f64),
    /// A number from the last look.
    Number(u32),
    /// What something says, in any case, exactly or in part.
    Text(String),
    /// The exact accessibility id that its author gave.
    Id(String),
}

impl Target {
    /// The target that the words of a command line say: `12`, `'#settings-save'`, `Save`, or two
    /// numbers, `640 400`, which are a place.
    pub fn parse(words: &[String]) -> Result<Self> {
        match words {
            [] => Err(invalid(
                "Say what to point at: a number from the last look, what it says, '#<id>' or a place, x y.",
            )),
            [x, y] => match (x.parse::<f64>(), y.parse::<f64>()) {
                (Ok(x), Ok(y)) if x.is_finite() && y.is_finite() => Ok(Self::Point(x, y)),
                _ => Err(invalid(format!(
                    "\"{x} {y}\" isn't a place on the screen: give x and y in points, or one word for what it says."
                ))),
            },
            [one] => {
                if let Ok(number) = one.parse::<u32>() {
                    Ok(Self::Number(number))
                } else if let Some(id) = one.strip_prefix('#') {
                    if id.is_empty() {
                        Err(invalid(
                            "'#' says the exact accessibility id of what to point at: '#settings-save'.",
                        ))
                    } else {
                        Ok(Self::Id(id.to_string()))
                    }
                } else if one.trim().is_empty() {
                    Err(invalid("What to point at is empty."))
                } else {
                    Ok(Self::Text(one.clone()))
                }
            }
            _ => Err(invalid(
                "Point at one thing: a number, one quoted text, '#<id>' or a place, x y. Quote a text that has spaces.",
            )),
        }
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidArgument, message)
}

/// What the screen is as the commands count it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    /// The picture's size in pixels.
    pub width: u32,
    pub height: u32,
    /// How many pixels make a point.
    pub scale: f64,
}

impl Screen {
    /// The screen in points.
    pub fn points(&self) -> Rect {
        Rect::new(
            0,
            0,
            (f64::from(self.width) / self.scale).round() as i64,
            (f64::from(self.height) / self.scale).round() as i64,
        )
    }
}

/// How much of the desktop a reading is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The application in front, which is quick to ask.
    Front,
    All,
}

/// What a guest's accessibility said, or why it didn't.
pub struct Reading {
    pub tree: Option<Tree>,
    /// Why there is no tree.
    pub problem: Option<String>,
}

/// Where a look, a target and a wait get what is on the screen from: the machine, or a test.
pub trait Source {
    fn screen(&mut self) -> Result<Screen>;
    /// Waits for the screen to settle if it was worked a moment ago, for a second at most.
    fn settle(&mut self) -> Result<()>;
    fn read(&mut self, scope: Scope, app: Option<&str>) -> Result<Reading>;
    /// A number that is the same for the same pixels, or `None` while the guest shows nothing.
    fn sample(&mut self) -> Result<Option<u64>>;
    /// What is written on the screen, or `None` if that couldn't be read: which isn't the same
    /// as nothing being written there.
    fn ocr(&mut self, area: Option<Rect>) -> Option<Vec<OcrLine>>;
}

/// Gives what is on the screen its numbers, which stay with an element from look to look.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Numbering {
    numbers: HashMap<String, u32>,
    next: u32,
}

/// The most that is kept of what has been numbered, so that a long session of looks stays small.
const LONGEST_MEMORY: usize = 20_000;

impl Numbering {
    /// Numbers `entries`, and returns them with their numbers. Two with the same name are told
    /// apart by their order, top to bottom. A number is never used again for another element.
    pub fn number(&mut self, entries: &[Entry]) -> Vec<(u32, Entry)> {
        if self.next == 0 {
            self.next = 1;
        }
        let mut seen: HashMap<String, u32> = HashMap::new();
        let numbered = entries
            .iter()
            .map(|entry| {
                let identity = entry.identity();
                let ordinal = seen.entry(identity.clone()).or_insert(0);
                let key = format!("{identity}\u{1f}{ordinal}");
                *ordinal += 1;
                let number = *self.numbers.entry(key).or_insert_with(|| {
                    let number = self.next;
                    self.next += 1;
                    number
                });
                (number, entry.clone())
            })
            .collect();
        if self.numbers.len() > LONGEST_MEMORY {
            // What has gone is forgotten oldest first: a number is a count, so its order is its age.
            let mut all: Vec<(String, u32)> = self.numbers.drain().collect();
            all.sort_by_key(|(_, number)| std::cmp::Reverse(*number));
            all.truncate(LONGEST_MEMORY / 2);
            self.numbers = all.into_iter().collect();
        }
        numbered
    }
}

/// What the last look showed: kept between commands, so that `look` and `click 12` can be two
/// of them.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Look {
    numbering: Numbering,
    /// By number: what the last look knew.
    table: BTreeMap<u32, Entry>,
    /// What the last look showed, for `--changes`.
    shown: BTreeMap<u32, Entry>,
    sequence: u32,
}

/// What a look is of: the options of the command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LookOptions {
    pub application: Option<String>,
    pub all: bool,
    pub changes: bool,
    pub ocr: bool,
    /// Only what is in this part of the screen, in points.
    pub region: Option<Rect>,
}

/// One line of a look.
#[derive(Debug, Clone, PartialEq)]
pub struct Numbered {
    pub number: u32,
    pub entry: Entry,
}

/// What a look found.
#[derive(Debug, Clone, Default)]
pub struct Found {
    /// The how-manieth look at this machine.
    pub sequence: u32,
    pub applications: Vec<String>,
    /// The application in front, when the look is of it.
    pub front: Option<String>,
    pub elements: Vec<Numbered>,
    /// With `--changes`: what the last look had and this one hasn't.
    pub removed: Vec<Numbered>,
    /// With `--changes`: the numbers in `elements` that the last look had in another state. The
    /// others in `elements` are new.
    pub changed: Vec<u32>,
    /// Left out to keep it short.
    pub omitted: usize,
    pub notes: Vec<String>,
}

/// What `--ocr` says on a computer that can't read pictures.
fn no_ocr() -> Error {
    Error::new(
        ErrorCode::Unsupported,
        "This computer can't read the text of a picture of the screen. Install tesseract (brew install tesseract, apt install tesseract-ocr) and try again: a Mac has no need of it.",
    )
}

fn problem_line(problem: &str) -> String {
    shown_line(problem, 200)
}

impl Look {
    /// What is on the screen now, numbered. Remembers it as what a target's number means.
    pub fn look(&mut self, source: &mut dyn Source, options: &LookOptions) -> Result<Found> {
        source.settle()?;
        let screen = source.screen()?;
        let area = screen.points();
        let scope = if options.all || options.application.is_some() {
            Scope::All
        } else {
            Scope::Front
        };
        let reading = source.read(scope, options.application.as_deref())?;
        let mut notes = Vec::new();
        let mut applications = Vec::new();
        let mut front = None;
        let mut entries = Vec::new();
        if let Some(problem) = &reading.problem {
            notes.push(format!(
                "read from the screen's pixels only: {}",
                problem_line(problem)
            ));
        }
        if let Some(tree) = &reading.tree {
            let desktop = Desktop::new(tree);
            entries = desktop.entries(area, options.all, options.application.as_deref());
            applications = desktop.application_names();
            front = if options.all || options.application.is_some() {
                None
            } else {
                desktop.front_name()
            };
            if desktop.is_truncated() {
                notes.push("the desktop has more than its guest tools tell".into());
            }
            notes.extend(tree.notes.iter().map(|note| problem_line(note)));
        }
        // Too little to go by: a login screen, or an application that draws itself.
        let readable = entries
            .iter()
            .filter(|entry| entry.name.is_some() || entry.value.is_some())
            .count();
        if options.ocr || readable < 3 {
            match source.ocr(options.region) {
                Some(lines) => entries = merge_ocr(&lines, &entries),
                // Asked for, and not to be had: a note would look like a screen with no text.
                None if options.ocr => return Err(no_ocr()),
                None => {}
            }
        }
        if let Some(region) = options.region {
            entries.retain(|entry| entry.frame.is_some_and(|frame| frame.intersects(&region)));
        }
        let numbered = self.numbering.number(&entries);
        self.table = numbered
            .iter()
            .map(|(number, entry)| (*number, entry.clone()))
            .collect();
        self.sequence += 1;
        let mut found = Found {
            sequence: self.sequence,
            applications,
            front,
            notes,
            ..Found::default()
        };
        let all: Vec<Numbered> = numbered
            .into_iter()
            .map(|(number, entry)| Numbered { number, entry })
            .collect();
        let mut shown = all.clone();
        if options.changes {
            let added: Vec<&Numbered> = all
                .iter()
                .filter(|line| !self.shown.contains_key(&line.number))
                .collect();
            let changed: Vec<&Numbered> = all
                .iter()
                .filter(|line| {
                    self.shown
                        .get(&line.number)
                        .is_some_and(|before| !before.looks_like(&line.entry))
                })
                .collect();
            let present: std::collections::HashSet<u32> = all.iter().map(|line| line.number).collect();
            found.removed = self
                .shown
                .iter()
                .filter(|(number, _)| !present.contains(number))
                .map(|(number, entry)| Numbered {
                    number: *number,
                    entry: entry.clone(),
                })
                .collect();
            found.changed = changed.iter().map(|line| line.number).collect();
            shown = changed.into_iter().chain(added).cloned().collect();
            shown.sort_by_key(|line| line.number);
        }
        if !options.all && shown.len() > LONGEST_LIST {
            found.omitted = shown.len() - LONGEST_LIST;
            shown.truncate(LONGEST_LIST);
        }
        found.elements = shown;
        self.shown = self.table.clone();
        Ok(found)
    }

    /// The place and the element that `target` means now: a number is checked against a fresh
    /// reading, so what moved is found where it is, and what has gone, or can't be told apart
    /// from others like it any more, fails: a click never lands on another element.
    pub fn locate(&mut self, source: &mut dyn Source, target: &Target) -> Result<Located> {
        match target {
            Target::Point(x, y) => {
                let screen = source.screen()?;
                let area = screen.points();
                if *x < 0.0 || *y < 0.0 || *x >= area.width as f64 || *y >= area.height as f64 {
                    return Err(invalid(format!(
                        "{}, {} isn't on the screen, which is {} by {}.",
                        number_text(*x),
                        number_text(*y),
                        area.width,
                        area.height
                    )));
                }
                Ok(Located {
                    number: None,
                    place: Some((*x, *y)),
                    entry: None,
                })
            }
            Target::Number(number) => {
                let known = self.table.get(number).cloned().ok_or_else(|| {
                    Error::new(
                        ErrorCode::NotFound,
                        format!("Nothing has the number {number}. Look first: its numbers are what to use."),
                    )
                })?;
                let entry = self.refreshed(source, known, *number)?;
                Ok(Located {
                    number: Some(*number),
                    place: entry.frame.map(|frame| frame.middle()),
                    entry: Some(entry),
                })
            }
            Target::Text(text) => {
                let (number, entry) = self.find(source, text)?;
                Ok(Located {
                    number: Some(number),
                    place: entry.frame.map(|frame| frame.middle()),
                    entry: Some(entry),
                })
            }
            Target::Id(id) => {
                let (number, entry) = self.find_identifier(source, id)?;
                Ok(Located {
                    number: Some(number),
                    place: entry.frame.map(|frame| frame.middle()),
                    entry: Some(entry),
                })
            }
        }
    }

    /// The element as it is now. Always looked up again: the screen may have changed in any
    /// number of ways since the last look, and acting on where something was is how the wrong
    /// thing gets clicked.
    fn refreshed(&mut self, source: &mut dyn Source, known: Entry, number: u32) -> Result<Entry> {
        let gone = |what: String| {
            Error::new(
                ErrorCode::NotFound,
                format!("[{number}] {what} isn't on the screen any more. Look again."),
            )
        };
        let what = format!("{} “{}”", known.role, known.label().unwrap_or(""));
        // What was read off the pixels is read there again, in the same place.
        let Some(_) = known.key.as_ref() else {
            source.settle()?;
            let Some(area) = known.frame else { return Ok(known) };
            let around = Rect::new(area.x - 8, area.y - 8, area.width + 16, area.height + 16);
            let Some(lines) = source.ocr(Some(around)) else {
                return Ok(known);
            };
            let wanted = letters(known.name.as_deref().unwrap_or(""));
            let Some(line) = lines.iter().find(|line| letters(&line.text).contains(&wanted)) else {
                return Err(gone(what));
            };
            let mut entry = known;
            entry.frame = Some(line.frame);
            return Ok(entry);
        };
        source.settle()?;
        let screen = source.screen()?.points();
        // Mostly it is in the application in front, and that is quick to ask.
        let mut alike: Vec<Entry> = Vec::new();
        for scope in [Scope::Front, Scope::All] {
            if !alike.is_empty() {
                break;
            }
            let reading = source.read(scope, None)?;
            let Some(tree) = reading.tree else {
                return Err(Error::new(
                    ErrorCode::Guest,
                    format!(
                        "Whether [{number}] is still there can't be told: {} Look again.",
                        problem_line(&reading.problem.unwrap_or_default())
                    ),
                ));
            };
            alike = Desktop::new(&tree)
                .entries(screen, true, None)
                .into_iter()
                .filter(|entry| entry.identity() == known.identity())
                .collect();
        }
        if alike.is_empty() {
            return Err(gone(what));
        }
        // As the last look had them, in its order.
        let before: Vec<(u32, &Entry)> = self
            .table
            .iter()
            .filter(|(_, entry)| entry.identity() == known.identity())
            .map(|(n, e)| (*n, e))
            .collect();
        let found = if before.len() == 1 && alike.len() == 1 {
            Some(alike[0].clone())
        } else if before.len() == alike.len() {
            // Several alike are only told apart by where they are. If that is as it was, it is
            // the same one. A row taken from a list moves the others up, each into the place of
            // the one before.
            let places = |entries: Vec<&Entry>| {
                let mut places: Vec<Option<Rect>> = entries.into_iter().map(|entry| entry.frame).collect();
                places.sort_by_key(|frame| frame.map(|frame| (frame.x, frame.y, frame.width, frame.height)));
                places
            };
            if places(before.iter().map(|(_, entry)| *entry).collect()) == places(alike.iter().collect()) {
                if known.frame.is_none() {
                    before
                        .iter()
                        .position(|(n, _)| *n == number)
                        .map(|index| alike[index].clone())
                } else {
                    alike.iter().find(|entry| entry.frame == known.frame).cloned()
                }
            } else {
                None
            }
        } else {
            None
        };
        let Some(found) = found else {
            return Err(Error::new(
                ErrorCode::Ambiguous,
                format!("[{number}] {what} is one of several alike, and they have changed. Look again."),
            ));
        };
        self.table.insert(number, found.clone());
        Ok(found)
    }

    /// The one thing on the screen that says `text`. Looks at what the guest tools tell first and
    /// at the pixels after that. Several things that say it are for whoever asked to tell apart.
    fn find(&mut self, source: &mut dyn Source, text: &str) -> Result<(u32, Entry)> {
        source.settle()?;
        let screen = source.screen()?.points();
        // Mostly it is in the application in front, and that is quick to ask.
        let front = source.read(Scope::Front, None)?;
        let front_entries = front
            .tree
            .as_ref()
            .map(|tree| Desktop::new(tree).entries(screen, false, None))
            .unwrap_or_default();
        if let Some(found) = self.choose(text, &front_entries)? {
            return Ok(found);
        }
        let everything = source
            .read(Scope::All, None)?
            .tree
            .as_ref()
            .map(|tree| Desktop::new(tree).entries(screen, true, None))
            .unwrap_or_default();
        if let Some(found) = self.choose(text, &everything)? {
            return Ok(found);
        }
        let Some(lines) = source.ocr(None) else {
            return Err(Error::new(
                ErrorCode::NotFound,
                format!(
                    "Nothing the guest tools tell says “{}”, and the screen's pixels couldn't be read on this computer.",
                    shown_line(text, 120)
                ),
            ));
        };
        if let Some(found) = self.choose(text, &merge_ocr(&lines, &everything))? {
            return Ok(found);
        }
        Err(Error::new(
            ErrorCode::NotFound,
            format!("Nothing on the screen says “{}”.", shown_line(text, 120)),
        ))
    }

    /// An author id is exact, across all applications, and is never guessed from text or pixels.
    fn find_identifier(&mut self, source: &mut dyn Source, id: &str) -> Result<(u32, Entry)> {
        source.settle()?;
        let screen = source.screen()?.points();
        let reading = source.read(Scope::All, None)?;
        let tree = reading.tree.ok_or_else(|| {
            Error::new(
                ErrorCode::Guest,
                format!(
                    "The parts of the screen couldn't be read: {}",
                    problem_line(&reading.problem.unwrap_or_default())
                ),
            )
        })?;
        let desktop = Desktop::new(&tree);
        let entries = desktop.entries(screen, true, None);
        let matches: Vec<&Entry> = entries
            .iter()
            .filter(|entry| entry.identifier.as_deref() == Some(id))
            .collect();
        let shown = shown_line(id, 240);
        match matches.len() {
            0 => Err(Error::new(
                ErrorCode::NotFound,
                format!("The id “{shown}” isn't on the screen."),
            )),
            1 => {
                if desktop.is_truncated() {
                    return Err(Error::new(
                        ErrorCode::Guest,
                        format!(
                            "Whether the id “{shown}” is unique can't be told: the guest tools didn't read the whole desktop."
                        ),
                    ));
                }
                let chosen = matches[0].clone();
                Ok(self.assign(&entries, &chosen))
            }
            _ => {
                let numbered = self.numbering.number(&entries);
                let listed: Vec<String> = numbered
                    .iter()
                    .filter(|(_, entry)| entry.identifier.as_deref() == Some(id))
                    .map(|(number, _)| format!("[{number}]"))
                    .collect();
                self.table.extend(numbered);
                Err(Error::new(
                    ErrorCode::Ambiguous,
                    format!(
                        "Several things have the id “{shown}”: {}. Use one's number.",
                        listed.join(", ")
                    ),
                ))
            }
        }
    }

    /// The one of `entries` that says `text`: exact before partial, and what takes a click before
    /// what only says so. Several that remain are an error that lists their numbers.
    fn choose(&mut self, text: &str, entries: &[Entry]) -> Result<Option<(u32, Entry)>> {
        for exactly in [true, false] {
            let matches: Vec<&Entry> = entries.iter().filter(|entry| entry.says(text, exactly)).collect();
            if matches.is_empty() {
                continue;
            }
            if matches.len() == 1 {
                return Ok(Some(self.assign(entries, matches[0])));
            }
            let usable: Vec<&Entry> = matches
                .iter()
                .copied()
                .filter(|entry| entry.is_interactive())
                .collect();
            if usable.len() == 1 {
                return Ok(Some(self.assign(entries, usable[0])));
            }
            let candidates = if usable.is_empty() { &matches } else { &usable };
            // A box and the field inside it, saying the same, are one thing to whoever asks: the
            // innermost.
            if let Some(inner) = innermost(candidates) {
                return Ok(Some(self.assign(entries, inner)));
            }
            let numbered = self.numbering.number(entries);
            let listed: Vec<String> = candidates
                .iter()
                .take(6)
                .filter_map(|candidate| {
                    numbered
                        .iter()
                        .find(|(_, entry)| entry == *candidate)
                        .map(|(number, _)| {
                            format!(
                                "[{number}] {} “{}”",
                                candidate.role,
                                shown_line(candidate.label().unwrap_or(""), 60)
                            )
                        })
                })
                .collect();
            self.table.extend(numbered);
            return Err(Error::new(
                ErrorCode::Ambiguous,
                format!(
                    "Several things say “{}”: {}{}. Use one's number.",
                    shown_line(text, 120),
                    listed.join(", "),
                    if candidates.len() > 6 { ", …" } else { "" }
                ),
            ));
        }
        Ok(None)
    }

    /// Numbers `entries`, remembers them as what a number means, and says which number `chosen`
    /// of them has, with it.
    fn assign(&mut self, entries: &[Entry], chosen: &Entry) -> (u32, Entry) {
        let numbered = self.numbering.number(entries);
        let number = numbered
            .iter()
            .find(|(_, entry)| entry == chosen)
            .map(|(number, _)| *number)
            .expect("the chosen one is among the entries");
        self.table.extend(numbered);
        (number, chosen.clone())
    }

    /// The elements of the last look, which a command may name by their numbers.
    pub fn known(&self, number: u32) -> Option<&Entry> {
        self.table.get(&number)
    }
}

fn number_text(number: f64) -> String {
    if number.fract() == 0.0 {
        format!("{number:.0}")
    } else {
        format!("{number:.1}")
    }
}

/// The one of `entries` that all the others hold, if there is one.
fn innermost<'a>(entries: &[&'a Entry]) -> Option<&'a Entry> {
    let placed: Vec<(&Entry, Rect)> = entries
        .iter()
        .filter_map(|entry| entry.frame.map(|frame| (*entry, frame)))
        .collect();
    if placed.len() != entries.len() {
        return None;
    }
    let (smallest, area) = placed.iter().min_by_key(|(_, frame)| frame.area())?;
    placed
        .iter()
        .all(|(_, frame)| frame.contains(area))
        .then_some(*smallest)
}

/// Where a target is now, and what it is.
#[derive(Debug, Clone)]
pub struct Located {
    /// Its number in the last look, for what is an element.
    pub number: Option<u32>,
    /// Its middle in points, or `None` for an element that has no place on the screen.
    pub place: Option<(f64, f64)>,
    pub entry: Option<Entry>,
}

/// Whether anything of `entries` says `text`, in part and in any case.
pub fn is_said(entries: &[Entry], text: &str) -> bool {
    entries.iter().any(|entry| entry.says(text, false))
}

/// Whether an element of `entries` has the author's `id`.
pub fn has_id(entries: &[Entry], id: &str) -> bool {
    entries
        .iter()
        .any(|entry| entry.identifier.as_deref() == Some(id))
}

/// What to wait for on a screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wait {
    /// For what moves on it to stop.
    Settle,
    /// For a text to show, in part and in any case.
    Text(String),
    /// For a text to go.
    Gone(String),
    /// For an id to show, exactly.
    Id(String),
    /// For an id to go.
    IdGone(String),
}

impl Wait {
    /// What is waited for, as a phrase: "“Done” to show".
    pub fn describe(&self) -> String {
        match self {
            Wait::Settle => "the screen to settle".into(),
            Wait::Text(text) => format!("“{}” to show", shown_line(text, 120)),
            Wait::Gone(text) => format!("“{}” to go", shown_line(text, 120)),
            Wait::Id(id) => format!("the id “{}” to show", shown_line(id, 240)),
            Wait::IdGone(id) => format!("the id “{}” to go", shown_line(id, 240)),
        }
    }

    /// How long to wait when no one says.
    pub fn default_timeout(&self) -> Duration {
        match self {
            Wait::Settle => Duration::from_secs(10),
            _ => Duration::from_secs(30),
        }
    }
}

/// How a wait on the screen ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waited {
    /// What was waited for happened. A screen that never settles is no failure, and is met.
    pub met: bool,
    pub took: Duration,
    /// What happened, as a sentence.
    pub message: String,
}

/// The screen is called quiet after this long without a change of a pixel.
const QUIET: Duration = Duration::from_millis(120);
/// A screen that has been quiet this long has settled.
const SETTLED: Duration = Duration::from_millis(400);
/// The parts of a screen are read this often at most, and its pixels for text this often.
const TREE_EVERY: Duration = Duration::from_millis(200);
const PIXELS_EVERY: Duration = Duration::from_secs(1);
/// The longest that anyone may wait.
pub const LONGEST_WAIT: Duration = Duration::from_secs(3600);

impl Look {
    /// Waits for `wait` on the screen, `timeout` at most.
    ///
    /// While the screen moves only its pixels are read, which nothing in the guest knows of: asking
    /// a desktop for its parts while it changes is what brings some of them down. The parts are
    /// read once the screen is quiet, and an id is polled, as it can change without any pixel
    /// doing so.
    pub fn until(&mut self, source: &mut dyn Source, wait: &Wait, timeout: Duration) -> Result<Waited> {
        let timeout = timeout.min(LONGEST_WAIT);
        let start = Instant::now();
        let took = |start: Instant| start.elapsed();
        let waits_for_id = matches!(wait, Wait::Id(_) | Wait::IdGone(_));
        let mut last_sample: Option<u64> = None;
        let mut quiet_since = start;
        // What changed since the parts and the pixels were read.
        let mut tree_old = true;
        let mut pixels_old = true;
        let mut last_tree: Option<Instant> = None;
        let mut last_pixels: Option<Instant> = None;
        let mut tree_entries: Vec<Entry> = Vec::new();
        let mut pixel_entries: Vec<Entry> = Vec::new();
        // Whether either could be read at all: not being able to read says nothing of what is there.
        let (mut tree_known, mut pixels_known) = (false, false);
        loop {
            let sample = source.sample()?;
            if sample.is_none() {
                // A guest that is restarting has no picture for a while, and it comes back by itself.
                last_sample = None;
            } else if sample != last_sample {
                last_sample = sample;
                tree_old = true;
                pixels_old = true;
                quiet_since = Instant::now();
            }
            let quiet = last_sample.is_some() && quiet_since.elapsed() >= QUIET;
            let mut result = None;
            if *wait == Wait::Settle {
                if last_sample.is_some() && quiet_since.elapsed() >= SETTLED {
                    result = Some(("the screen settled".to_string(), true));
                }
            } else {
                let reads_tree = quiet
                    && (tree_old || waits_for_id)
                    && last_tree.is_none_or(|at| at.elapsed() >= TREE_EVERY);
                let reads_pixels = !waits_for_id
                    && quiet
                    && pixels_old
                    && last_pixels.is_none_or(|at| at.elapsed() >= PIXELS_EVERY);
                if reads_tree {
                    tree_old = false;
                    last_tree = Some(Instant::now());
                    let screen = source.screen()?.points();
                    let reading = source.read(Scope::All, None)?;
                    tree_known = reading.tree.is_some();
                    let truncated = reading.tree.as_ref().is_some_and(|tree| tree.truncated);
                    tree_entries = reading
                        .tree
                        .as_ref()
                        .map(|tree| Desktop::new(tree).entries(screen, true, None))
                        .unwrap_or_default();
                    match wait {
                        Wait::Id(id) if has_id(&tree_entries, id) => {
                            result = Some((format!("{} is on the screen", wait.describe_id()), true));
                        }
                        Wait::IdGone(id) if tree_known && !truncated && !has_id(&tree_entries, id) => {
                            result = Some((format!("{} has gone", wait.describe_id()), true));
                        }
                        _ => {}
                    }
                }
                if reads_pixels && result.is_none() {
                    pixels_old = false;
                    last_pixels = Some(Instant::now());
                    let lines = source.ocr(None);
                    pixels_known = lines.is_some();
                    pixel_entries = merge_ocr(&lines.unwrap_or_default(), &[]);
                }
                if result.is_none() && (reads_tree || reads_pixels) {
                    let said = |text: &str| is_said(&tree_entries, text) || is_said(&pixel_entries, text);
                    match wait {
                        Wait::Text(text) if said(text) => {
                            result = Some((format!("“{}” is on the screen", shown_line(text, 120)), true));
                        }
                        // Gone is only gone when what can be read of this screen says so, and
                        // something can be read.
                        Wait::Gone(text)
                            if quiet
                                && !tree_old
                                && !pixels_old
                                && (tree_known || pixels_known)
                                && !said(text) =>
                        {
                            result = Some((format!("“{}” has gone", shown_line(text, 120)), true));
                        }
                        _ => {}
                    }
                }
            }
            if let Some((message, met)) = result {
                let took = took(start);
                return Ok(Waited {
                    met,
                    took,
                    message: format!("{message} after {}", seconds_text(took)),
                });
            }
            if start.elapsed() >= timeout {
                let took = took(start);
                return Ok(if *wait == Wait::Settle {
                    // A screen that keeps moving, such as a video, is no failure: waiting for it to
                    // settle is only ever a courtesy.
                    Waited {
                        met: true,
                        took,
                        message: format!("the screen was still changing after {}", seconds_text(took)),
                    }
                } else {
                    Waited {
                        met: false,
                        took,
                        message: format!("Waited {} for {}.", seconds_text(timeout), wait.describe()),
                    }
                });
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Wait {
    fn describe_id(&self) -> String {
        match self {
            Wait::Id(id) | Wait::IdGone(id) => format!("id “{}”", shown_line(id, 240)),
            _ => String::new(),
        }
    }
}

fn seconds_text(duration: Duration) -> String {
    format!("{:.1} s", duration.as_secs_f64())
}

#[cfg(test)]
mod tests;
