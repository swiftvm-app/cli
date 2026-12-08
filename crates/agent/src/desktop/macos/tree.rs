//! Reading what is on the screen from accessibility, which applications describe themselves to
//! for the benefit of screen readers, and doing something to one part of it. This runs in the
//! helper that is in the account's session.

use std::time::{Duration, Instant};

use proto::agent::{Act, Do, Elements};
use proto::desktop::{Part, Tree};
use proto::{Error, ErrorCode};

use super::ax::{self, Element, Object};

/// How deep the tree goes: an application is at 0, its windows at 1.
const DEPTH: usize = 40;
/// How many parts a reading has at most, and how many children one part has.
const NODES: usize = 3000;
const CHILDREN: usize = 500;
/// How much of a text is passed on.
const TEXT: usize = 200;
/// How long an application gets to answer. One that hangs must not hold everything up.
const PATIENCE: f32 = 2.0;
/// How long a reading may take altogether.
const BUDGET: Duration = Duration::from_secs(25);

/// What nearly every part can do, which says nothing about any one of them.
const COMMON_ACTIONS: [&str; 4] = [
    "AXShowMenu",
    "AXScrollToVisible",
    "AXShowDefaultUI",
    "AXShowAlternateUI",
];

/// What is read of each part, in one call. The order is what [`Facts::read`] counts on.
const ATTRIBUTES: [&str; 14] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXValue",
    "AXEnabled",
    "AXFocused",
    "AXSelected",
    "AXExpanded",
    "AXMain",
    "AXPosition",
    "AXSize",
    "AXChildren",
    "AXIdentifier",
];

/// What is on the screen of a part that the system says of it, before it is put in words.
#[derive(Debug, Default, Clone, PartialEq)]
struct Facts {
    role: String,
    subrole: Option<String>,
    title: Option<String>,
    description: Option<String>,
    value: Option<Value>,
    enabled: Option<bool>,
    focused: bool,
    selected: bool,
    expanded: bool,
    main: bool,
    identifier: Option<String>,
    bounds: Option<[i64; 4]>,
}

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Text(String),
    Number(f64),
}

impl Facts {
    /// Reads what [`ATTRIBUTES`] asked for. Says whether a place or size failed in a way that
    /// means that something wasn't read, rather than that the part has none.
    fn read(values: &[Object]) -> (Self, bool) {
        let text = |index: usize| values[index].text().filter(|text| !text.is_empty());
        let flag = |index: usize| values[index].truthy();
        let mut incomplete = false;
        for index in [10, 11] {
            if let Some(failure) = values[index].failure()
                && !failure.is_absent()
            {
                incomplete = true;
            }
        }
        let value = values[4]
            .text()
            .map(Value::Text)
            .or_else(|| values[4].float().map(Value::Number));
        let bounds = match (values[10].point(), values[11].size()) {
            (Some(origin), Some(size)) if size.width > 0.0 && size.height > 0.0 => Some([
                origin.x.round() as i64,
                origin.y.round() as i64,
                size.width.round() as i64,
                size.height.round() as i64,
            ]),
            _ => None,
        };
        let facts = Self {
            role: values[0].text().unwrap_or_else(|| "AXUnknown".into()),
            subrole: text(1),
            title: text(2),
            description: text(3),
            value,
            enabled: flag(5),
            focused: flag(6) == Some(true),
            selected: flag(7) == Some(true),
            expanded: flag(8) == Some(true),
            main: flag(9) == Some(true),
            identifier: text(13),
            bounds,
        };
        (facts, incomplete)
    }

    /// The part as it goes to the host. `active` is whether its application is in front.
    fn part(&self, id: String, active: bool) -> Part {
        let name = self.title.clone().or_else(|| self.description.clone());
        let description = self.title.as_ref().and(self.description.clone());
        let mut states = Vec::new();
        if active && (self.role == "AXApplication" || self.main) {
            states.push("active");
        }
        if self.focused {
            states.push("focused");
        }
        if self.selected {
            states.push("selected");
        }
        if self.expanded {
            states.push("expanded");
        }
        if self.enabled == Some(false) {
            states.push("disabled");
        }
        // A number of a box that is ticked, a button that stays down or a triangle that is open
        // is a state, and no use as a number.
        let mut value = self.value.clone();
        if let Some(Value::Number(number)) = value {
            let on = (number - 1.0).abs() < f64::EPSILON;
            let settled = on || number == 0.0;
            match self.role.as_str() {
                "AXCheckBox" | "AXRadioButton" | "AXSwitch" | "AXMenuItem" if settled => {
                    if on {
                        states.push("checked");
                    }
                    value = None;
                }
                "AXDisclosureTriangle" if settled => {
                    if on && !states.contains(&"expanded") {
                        states.push("expanded");
                    }
                    value = None;
                }
                "AXButton" | "AXPopUpButton" if self.subrole.as_deref() == Some("AXToggle") && settled => {
                    if on {
                        states.push("pressed");
                    }
                    value = None;
                }
                _ => {}
            }
        }
        if self.is_text() {
            states.push("editable");
        }
        if self.subrole.as_deref() == Some("AXSecureTextField") {
            states.push("secure");
        }
        let value = match value {
            // What a field holds is kept when it is what the field is called too, to read it back.
            Some(Value::Text(text))
                if !text.is_empty() && (self.is_text() || Some(&text) != name.as_ref()) =>
            {
                Some(shorten(&text))
            }
            Some(Value::Number(number)) => Some(number_text(number)),
            _ => None,
        };
        Part {
            id,
            identifier: self.identifier.clone(),
            role: self.role.clone(),
            name: name.map(|name| shorten(&name)),
            description: description.map(|text| shorten(&text)),
            value,
            states: states.into_iter().map(String::from).collect(),
            bounds: self.bounds,
            children: Vec::new(),
        }
    }

    /// Whether it is a field that takes text, as far as what it is says.
    fn is_text(&self) -> bool {
        matches!(
            self.role.as_str(),
            "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField"
        ) || matches!(
            self.subrole.as_deref(),
            Some("AXSearchField" | "AXSecureTextField")
        )
    }
}

/// Whether the part says anything of itself, which a box that only holds others doesn't.
fn tells(part: &Part, actions: bool) -> bool {
    actions
        || part.identifier.is_some()
        || part.name.is_some()
        || part.description.is_some()
        || part.value.is_some()
        || !part.states.is_empty()
}

fn shorten(text: &str) -> String {
    text.chars().take(TEXT).collect()
}

/// A number as a person writes it: `1`, not `1.0`.
fn number_text(number: f64) -> String {
    if number.fract() == 0.0 && number.abs() < 1e15 {
        format!("{}", number as i64)
    } else {
        format!("{number}")
    }
}

// MARK: Reading

/// The applications that have something to say, and the Dock, in the order they are in front.
struct Reader {
    deadline: Instant,
    count: usize,
    truncated: bool,
    notes: Vec<String>,
}

/// What draws above applications all the time, and has nothing to say to anyone.
const BACKDROPS: [&str; 8] = [
    "Window Server",
    "Dock",
    "SystemUIServer",
    "Control Center",
    "Notification Center",
    "TextInputMenuAgent",
    "Wallpaper",
    "CursorUIViewService",
];

/// The applications that have a window on the screen, the one in front first, and the Dock.
fn applications(windows: &[ax::Window]) -> Vec<(i32, String)> {
    let mut found: Vec<(i32, String)> = Vec::new();
    // Layer zero is where applications' own windows are. Above it are the menu bar's extras,
    // which say nothing, and Spotlight and the system's questions, which do.
    for window in windows {
        if found.iter().any(|(process, _)| *process == window.process) {
            continue;
        }
        if window.layer != 0 && BACKDROPS.contains(&window.owner.as_str()) {
            continue;
        }
        found.push((window.process, window.owner.clone()));
    }
    if let Some(dock) = windows.iter().find(|window| window.owner == "Dock")
        && !found.iter().any(|(process, _)| *process == dock.process)
    {
        found.push((dock.process, "Dock".into()));
    }
    found
}

/// What is on the screen as a tree of its parts.
pub fn elements(request: &Elements) -> Result<Tree, Error> {
    require_access()?;
    let mut apps = applications(&ax::windows());
    let front = front_process().or_else(|| apps.first().map(|(process, _)| *process));
    if request.front {
        apps.retain(|(process, _)| Some(*process) == front);
    }
    if let Some(wanted) = &request.app {
        let wanted = wanted.to_lowercase();
        apps.retain(|(_, name)| name.to_lowercase().contains(&wanted));
    }
    let mut reader = Reader {
        deadline: Instant::now() + BUDGET,
        count: 0,
        truncated: false,
        notes: Vec::new(),
    };
    let mut parts = Vec::new();
    for (process, name) in apps {
        parts.extend(reader.application(process, &name, Some(process) == front));
    }
    Ok(Tree {
        applications: parts,
        truncated: reader.truncated,
        notes: reader.notes,
    })
}

fn require_access() -> Result<(), Error> {
    if ax::is_trusted(false) {
        return Ok(());
    }
    Err(Error::new(
        ErrorCode::Guest,
        format!(
            "macOS hasn't let the guest tools read what is on this Mac's screen yet, or act on it. `{} allow <machine>` has it allowed. Or turn on {} in the guest, under System Settings › Privacy & Security › Device Control and Data Access, which earlier versions of macOS call Accessibility.",
            proto::NAME,
            super::program_name()
        ),
    ))
}

/// The process of the application that has the keyboard.
fn front_process() -> Option<i32> {
    let system = Element::system_wide();
    system.patience(PATIENCE);
    Element::from(system.attribute("AXFocusedApplication").ok()?).process()
}

impl Reader {
    fn application(&mut self, process: i32, name: &str, active: bool) -> Option<Part> {
        let element = Element::application(process);
        element.patience(PATIENCE);
        let mut part = self
            .describe(&element, &process.to_string(), DEPTH, 0, active)
            .pop()?;
        // One without a window has nothing to show.
        if part.children.is_empty() {
            return None;
        }
        if part.name.is_none() && !name.is_empty() {
            part.name = Some(name.to_string());
        }
        Some(part)
    }

    /// What there is to show of `element`: the part itself with what is in it, or, for a box
    /// that says nothing of itself, only what is in it. An application is at level 0, its
    /// windows at 1.
    fn describe(
        &mut self,
        element: &Element,
        path: &str,
        depth: usize,
        level: usize,
        active: bool,
    ) -> Vec<Part> {
        if self.count >= NODES || Instant::now() > self.deadline {
            if self.notes.is_empty() && self.count < NODES {
                self.notes.push(format!(
                    "Stopped reading after {} seconds: an application was slow to answer.",
                    BUDGET.as_secs()
                ));
            }
            self.truncated = true;
            return Vec::new();
        }
        let values = match element.attributes(&ATTRIBUTES) {
            Ok(values) if values.len() == ATTRIBUTES.len() => values,
            other => {
                self.truncated = true;
                if level == 0 {
                    let why = other.err().map_or_else(
                        || "an odd answer".into(),
                        |failure| format!("error {}", failure.0),
                    );
                    self.notes.push(format!(
                        "Couldn't read the application with process {path}: {why}."
                    ));
                }
                return Vec::new();
            }
        };
        self.count += 1;
        let (facts, incomplete) = Facts::read(&values);
        self.truncated |= incomplete;
        let mut part = facts.part(key_of(path, &facts), active);
        if facts.is_text() && !element.is_settable("AXValue") {
            part.states.retain(|state| state != "editable");
        }
        let actions = element
            .actions()
            .into_iter()
            .any(|action| !COMMON_ACTIONS.contains(&action.as_str()));

        if let Some(children) = values[12].items() {
            if children.len() > CHILDREN || depth == 0 && !children.is_empty() {
                self.truncated = true;
            }
            if depth > 0 {
                for (index, child) in children.into_iter().take(CHILDREN).enumerate() {
                    let child = Element::from(child);
                    part.children.extend(self.describe(
                        &child,
                        &format!("{path}/{index}"),
                        depth - 1,
                        level + 1,
                        active,
                    ));
                }
            }
        }
        if level < 2 || tells(&part, actions) {
            vec![part]
        } else {
            part.children
        }
    }
}

// MARK: Acting

/// The part that a key names, with what it is.
struct Found {
    element: Element,
    process: i32,
    role: String,
    name: String,
}

/// The key that names a part: where it is, by the process and the way down by children's
/// indexes, and what it is there, by its role, its name and its identifier. Where it is can
/// change under a window that opens or closes, so an action asks that what it finds there is
/// the same, and never acts on whatever has taken that place.
fn key_of(path: &str, facts: &Facts) -> String {
    let name = facts.title.as_ref().or(facts.description.as_ref());
    format!(
        "{path}@{}{SEPARATOR}{}{SEPARATOR}{}",
        facts.role,
        clipped(name.map_or("", String::as_str)),
        facts.identifier.as_deref().unwrap_or("")
    )
}

/// What divides the role, the name and the identifier in a key: no name has it.
const SEPARATOR: char = '\u{1f}';

/// The part of a name that a key keeps.
fn clipped(name: &str) -> String {
    name.chars().take(64).collect()
}

/// What a key says of a part: where it is, and what it is there.
#[derive(Debug, PartialEq)]
struct Key<'a> {
    process: i32,
    way: Vec<usize>,
    role: Option<&'a str>,
    name: Option<&'a str>,
    identifier: Option<&'a str>,
}

fn parse_key(key: &str) -> Option<Key<'_>> {
    let (path, rest) = match key.split_once('@') {
        Some((path, rest)) => (path, Some(rest)),
        None => (key, None),
    };
    let mut steps = path.split('/');
    let process = steps.next()?.parse::<i32>().ok().filter(|process| *process > 0)?;
    let way = steps
        .map(|step| step.parse().ok())
        .collect::<Option<Vec<usize>>>()?;
    let mut said = rest.into_iter().flat_map(|rest| rest.split(SEPARATOR));
    Some(Key {
        process,
        way,
        role: said.next(),
        name: said.next(),
        identifier: said.next(),
    })
}

fn gone(key: &str) -> Error {
    Error::new(
        ErrorCode::NotFound,
        format!(
            "Nothing on the screen has the id “{}” any more. Read the desktop again.",
            key.split(SEPARATOR)
                .next()
                .unwrap_or_default()
                .chars()
                .take(64)
                .collect::<String>()
        ),
    )
}

fn find(key: &str) -> Result<Found, Error> {
    let Key {
        process,
        way,
        role,
        name: said_name,
        identifier: said_identifier,
    } = parse_key(key).ok_or_else(|| gone(key))?;
    let mut element = Element::application(process);
    element.patience(PATIENCE);
    for index in way {
        let mut children = element.children().map_err(|_| gone(key))?;
        if index >= children.len() {
            return Err(gone(key));
        }
        element = children.swap_remove(index);
    }
    let actual = element
        .attribute("AXRole")
        .ok()
        .and_then(|role| role.text())
        .ok_or_else(|| gone(key))?;
    // The same place on the screen, and a different part: the desktop has changed since.
    if role.is_some_and(|role| role != actual) {
        return Err(gone(key));
    }
    let name = ["AXTitle", "AXDescription"]
        .iter()
        .find_map(|attribute| {
            element
                .attribute(attribute)
                .ok()
                .and_then(|value| value.text())
                .filter(|text| !text.is_empty())
        })
        .unwrap_or_default();
    // The same role in the same place, and another part: a sibling has taken its place.
    let identifier = element
        .attribute("AXIdentifier")
        .ok()
        .and_then(|value| value.text())
        .unwrap_or_default();
    if said_name.is_some_and(|said| said != clipped(&name))
        || said_identifier.is_some_and(|said| said != identifier)
    {
        return Err(gone(key));
    }
    Ok(Found {
        element,
        process,
        role: actual,
        name,
    })
}

impl Found {
    /// The part, for messages.
    fn what(&self) -> String {
        let role = self.role.strip_prefix("AX").unwrap_or(&self.role);
        format!("The {role} “{}”", self.name.chars().take(64).collect::<String>())
    }

    fn failed(&self, what: &str) -> Error {
        Error::new(ErrorCode::Guest, format!("{} {what}", self.what()))
    }
}

/// What opens a menu when it is given a Return: the buttons that hold one, and the menu bar's
/// items.
const MENU_HOLDERS: [&str; 3] = ["AXPopUpButton", "AXMenuButton", "AXMenuBarItem"];

/// Opens the menu of the part that `key` names, which `focus` has just given the keyboard to, and
/// only if it still has it and none is open: a pop-up button, a menu button, or a menu bar item
/// (which the keyboard is never on, and `focus` takes in name only). What is asked of is what the
/// host says was focused, and the system is asked whether that still holds, not trusted: where it
/// doesn't, or a menu is open already (a Return then chooses what is chosen in it), the answer is
/// `unsupported`, and the host presses the real key.
fn show_menu(key: &str) -> Result<(), Error> {
    let none = || {
        Error::new(
            ErrorCode::Unsupported,
            "What has the keyboard has no menu to open.",
        )
    };
    if key.is_empty() {
        return Err(none());
    }
    let found = find(key).map_err(|_| none())?;
    if !MENU_HOLDERS.contains(&found.role.as_str()) {
        return Err(none());
    }
    let open = if found.role == "AXMenuBarItem" {
        found
            .element
            .attribute("AXSelected")
            .ok()
            .and_then(|selected| selected.truthy())
            == Some(true)
    } else {
        // It has the keyboard, which a menu bar item can't, and a menu under it is open.
        let focused = found
            .element
            .attribute("AXFocused")
            .ok()
            .and_then(|focused| focused.truthy());
        if focused != Some(true) {
            return Err(none());
        }
        found.element.children().is_ok_and(|children| {
            children.iter().any(|child| {
                child
                    .attribute("AXRole")
                    .ok()
                    .and_then(|role| role.text())
                    .is_some_and(|role| role == "AXMenu")
            })
        })
    };
    if open {
        return Err(none());
    }
    ["AXShowMenu", "AXPress"]
        .iter()
        .find_map(|action| found.element.perform(action).ok())
        .ok_or_else(|| Error::new(ErrorCode::Guest, "The menu didn't open."))
}

pub fn act(request: &Act) -> Result<(), Error> {
    require_access()?;
    if request.action == Do::ShowMenu {
        return show_menu(&request.key);
    }
    let found = find(&request.key)?;
    match request.action {
        Do::ShowMenu => unreachable!("done above"),
        Do::Focus => focus(&found),
        Do::Set => {
            let text = request
                .text
                .as_deref()
                .ok_or_else(|| Error::new(ErrorCode::InvalidArgument, "The request has no text."))?;
            set(&found, text)
        }
    }
}

fn focus(found: &Found) -> Result<(), Error> {
    // The keyboard goes to the application in front.
    let application = Element::application(found.process);
    application.patience(PATIENCE);
    let fronted = application.set("AXFrontmost", &Object::truth()).is_ok();
    match found.role.as_str() {
        "AXApplication" => {
            if fronted {
                Ok(())
            } else {
                Err(found.failed("can't be brought to the front this way. Click on it instead."))
            }
        }
        "AXWindow" => {
            let raised = found.element.perform("AXRaise").is_ok();
            let main = found.element.set("AXMain", &Object::truth()).is_ok();
            let focused = found.element.set("AXFocused", &Object::truth()).is_ok();
            if raised || main || focused {
                Ok(())
            } else {
                Err(found.failed("can't be raised this way. Click on it instead."))
            }
        }
        // The menu bar isn't in the keyboard's reach: it takes it in name, and a Return after
        // opens its menu ([`Do::ShowMenu`]), which is all a person would do with it.
        "AXMenuBarItem" => Ok(()),
        _ => {
            let refused = || found.failed("can't be given the keyboard this way. Click on it instead.");
            found
                .element
                .set("AXFocused", &Object::truth())
                .map_err(|_| refused())?;
            // Some parts say yes and keep the keyboard where it was, as a menu of the menu bar
            // does: then it isn't theirs, and a key that follows would go to something else.
            let held = settle(
                || {
                    found
                        .element
                        .attribute("AXFocused")
                        .ok()
                        .and_then(|value| value.truthy())
                },
                |held| *held,
            );
            if held == Some(false) {
                Err(refused())
            } else {
                Ok(())
            }
        }
    }
}

/// Puts `text` in a field as a person would: gives it the keyboard, selects what is in it,
/// and has what is typed replace that. Reads the field again, and says if it isn't what was
/// asked for, as some applications say yes and do nothing.
fn set(found: &Found, text: &str) -> Result<(), Error> {
    let element = &found.element;
    let before = element.attribute("AXValue").ok();
    // A slider or a stepper takes a number.
    if before
        .as_ref()
        .is_some_and(|current| current.text().is_none() && current.float().is_some())
    {
        let wanted: f64 = text.trim().parse().map_err(|_| {
            found.failed(&format!(
                "takes a number, and “{}” isn't one.",
                text.chars().take(32).collect::<String>()
            ))
        })?;
        element
            .set("AXValue", &Object::number(wanted))
            .map_err(|failure| found.failed(&format!("didn't take the number (error {}).", failure.0)))?;
        let now = settle(
            || element.attribute("AXValue").ok().and_then(|value| value.float()),
            |now| (now - wanted).abs() < 1e-6,
        );
        return match now {
            Some(now) if (now - wanted).abs() < 1e-6 => Ok(()),
            Some(now) => Err(found.failed(&format!(
                "is at {} after it was set to {}.",
                number_text(now),
                number_text(wanted)
            ))),
            None => Err(found.failed("can't be read back after it was set.")),
        };
    }
    if !element.is_settable("AXValue") && !element.is_settable("AXSelectedText") {
        // What the host answers by typing it, as a person would.
        return Err(Error::new(
            ErrorCode::Unsupported,
            format!("{} doesn't take text this way.", found.what()),
        ));
    }
    // What a secret field says of itself is dots.
    let secret = element
        .attribute("AXSubrole")
        .ok()
        .and_then(|role| role.text())
        .is_some_and(|role| role == "AXSecureTextField");
    let read = || element.attribute("AXValue").ok().and_then(|value| value.text());
    let is_it = |now: &String| same_text(now, text);
    _ = element.set("AXFocused", &Object::truth());

    let mut attempts = Vec::new();
    if !text.is_empty() {
        // Select all, and type over it.
        let length = before
            .as_ref()
            .and_then(Object::text)
            .map_or(0, |held| held.encode_utf16().count());
        _ = element.set("AXSelectedTextRange", &Object::range(0, length));
        attempts.push("AXSelectedText");
    }
    attempts.push("AXValue");
    for attribute in attempts {
        if element.set(attribute, &Object::string(text)).is_err() {
            continue;
        }
        if secret {
            return Ok(());
        }
        if settle(read, is_it).is_some_and(|now| is_it(&now)) {
            return Ok(());
        }
    }
    if text.is_empty() {
        // Select all, and delete.
        let length = read().map_or(0, |held| held.encode_utf16().count());
        _ = element.set("AXSelectedTextRange", &Object::range(0, length));
        if element.set("AXSelectedText", &Object::string("")).is_ok()
            && settle(read, is_it).is_some_and(|now| is_it(&now))
        {
            return Ok(());
        }
    }
    let holds = read().map(|now| shorten(&now));
    Err(found.failed(&match holds {
        Some(holds) => format!("didn't take the text: it holds “{holds}”."),
        None => "didn't take the text, and can't be read to see what it holds.".to_string(),
    }))
}

/// Reads until `enough` says that it is what it should be, for a moment: applications take a
/// little while to show what was done to them.
fn settle<T>(read: impl Fn() -> Option<T>, enough: impl Fn(&T) -> bool) -> Option<T> {
    let mut last = None;
    for _ in 0..6 {
        std::thread::sleep(Duration::from_millis(40));
        last = read();
        if last.as_ref().is_some_and(&enough) {
            break;
        }
    }
    last
}

/// Whether two texts are the same, line endings aside, which fields change.
fn same_text(held: &str, wanted: &str) -> bool {
    held.replace("\r\n", "\n").replace('\r', "\n") == wanted.replace("\r\n", "\n").replace('\r', "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(role: &str) -> Facts {
        Facts {
            role: role.into(),
            ..Facts::default()
        }
    }

    #[test]
    fn a_key_says_where_to_look_and_what_to_find() {
        let key = |process, way: Vec<usize>, role, name, identifier| {
            Some(Key {
                process,
                way,
                role,
                name,
                identifier,
            })
        };
        assert_eq!(
            parse_key("412/0/3/1@AXButton\u{1f}Save\u{1f}save-1"),
            key(412, vec![0, 3, 1], Some("AXButton"), Some("Save"), Some("save-1"))
        );
        assert_eq!(
            parse_key("412@AXApplication\u{1f}\u{1f}"),
            key(412, vec![], Some("AXApplication"), Some(""), Some(""))
        );
        assert_eq!(parse_key("412/2"), key(412, vec![2], None, None, None));
        for wrong in ["", "x/1", "0/1", "-4/1", "5/a", "5//1", "5/-1"] {
            assert_eq!(parse_key(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn a_part_is_named_by_its_title_and_then_by_its_description() {
        let mut button = facts("AXButton");
        button.description = Some("Close".into());
        let part = button.part("1@AXButton".into(), false);
        assert_eq!(
            (part.name.as_deref(), part.description.as_deref()),
            (Some("Close"), None)
        );
        button.title = Some("Save".into());
        let part = button.part("1@AXButton".into(), false);
        assert_eq!(
            (part.name.as_deref(), part.description.as_deref()),
            (Some("Save"), Some("Close"))
        );
    }

    #[test]
    fn states_say_what_the_system_does() {
        let mut field = facts("AXTextField");
        field.focused = true;
        field.enabled = Some(false);
        field.value = Some(Value::Text("hello".into()));
        let part = field.part("1".into(), true);
        assert_eq!(part.states, ["focused", "disabled", "editable"]);
        assert_eq!(part.value.as_deref(), Some("hello"));

        let mut window = facts("AXWindow");
        window.main = true;
        assert_eq!(window.part("1".into(), true).states, ["active"]);
        assert!(window.part("1".into(), false).states.is_empty());
        assert_eq!(facts("AXApplication").part("1".into(), true).states, ["active"]);
    }

    #[test]
    fn a_number_that_is_a_state_isnt_also_a_value() {
        let mut ticked = facts("AXCheckBox");
        ticked.value = Some(Value::Number(1.0));
        let part = ticked.part("1".into(), false);
        assert_eq!(
            (part.states.as_slice(), part.value),
            (["checked".to_string()].as_slice(), None)
        );
        ticked.value = Some(Value::Number(0.0));
        let part = ticked.part("1".into(), false);
        assert!(part.states.is_empty() && part.value.is_none());

        let mut slider = facts("AXSlider");
        slider.value = Some(Value::Number(0.25));
        assert_eq!(slider.part("1".into(), false).value.as_deref(), Some("0.25"));
        slider.value = Some(Value::Number(50.0));
        assert_eq!(slider.part("1".into(), false).value.as_deref(), Some("50"));

        let mut toggle = facts("AXButton");
        toggle.subrole = Some("AXToggle".into());
        toggle.value = Some(Value::Number(1.0));
        assert_eq!(toggle.part("1".into(), false).states, ["pressed"]);
    }

    #[test]
    fn a_value_that_repeats_the_name_or_is_long_is_cut() {
        let mut label = facts("AXStaticText");
        label.title = Some("Name".into());
        label.value = Some(Value::Text("Name".into()));
        assert_eq!(label.part("1".into(), false).value, None);
        label.value = Some(Value::Text("é".repeat(500)));
        assert_eq!(label.part("1".into(), false).value.unwrap().chars().count(), TEXT);
    }

    #[test]
    fn only_what_tells_something_is_kept() {
        let silent = facts("AXGroup").part("1".into(), false);
        assert!(!tells(&silent, false));
        assert!(tells(&silent, true));
        let mut named = facts("AXGroup");
        named.identifier = Some("sidebar".into());
        assert!(tells(&named.part("1".into(), false), false));
    }

    #[test]
    fn applications_are_in_front_first_with_the_dock_last_and_no_backdrops() {
        let window = |process, owner: &str, layer| ax::Window {
            process,
            owner: owner.into(),
            layer,
            bounds: ax::Rect::default(),
        };
        let found = applications(&[
            window(7, "Spotlight", 20),
            window(7, "Spotlight", 0),
            window(2, "Control Center", 25),
            window(3, "TextEdit", 0),
            window(5, "Dock", 20),
            window(4, "Safari", 0),
            window(3, "TextEdit", 0),
        ]);
        let names: Vec<_> = found
            .iter()
            .map(|(process, name)| (*process, name.as_str()))
            .collect();
        assert_eq!(
            names,
            [(7, "Spotlight"), (3, "TextEdit"), (4, "Safari"), (5, "Dock")]
        );
    }

    #[test]
    fn text_is_the_same_with_other_line_endings() {
        assert!(same_text("a\r\nb\rc", "a\nb\nc"));
        assert!(!same_text("a", "b"));
        assert_eq!(number_text(3.0), "3");
        assert_eq!(number_text(-0.5), "-0.5");
    }
}
