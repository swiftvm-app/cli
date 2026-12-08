//! The commands that work a guest's screen, one after the other in one process: `look`, `click`,
//! `move`, `drag`, `scroll`, `focus`, `set`, `until`, `type`, `key`, `open`, `clipboard` and
//! `screenshot`. `--then` strings several of them together, with the numbers of one look
//! staying what they were for the next.

use std::path::PathBuf;
use std::time::Duration;

use host::elements::{Entry, Found, LookOptions, Numbered, Rect, Screen, Target, Wait};
use host::{Acted, Button, Direction, Error, ErrorCode, Host, Looked, Result, Session};
use serde_json::{Value, json};

use crate::{Arguments, Done, desktop, invalid, plain};

/// Exits: a wait ran out of time, and what was asked couldn't be.
pub const TIMED_OUT: u8 = 124;
pub const COULD_NOT_ASK: u8 = 125;

/// The commands that `--then` joins.
pub const COMMANDS: &[&str] = &[
    "look",
    "click",
    "move",
    "drag",
    "scroll",
    "focus",
    "set",
    "until",
    "type",
    "key",
    "open",
    "clipboard",
    "screenshot",
];

/// The exit status of an error that ended `step`: 124 if a wait ran out of time, and only that
/// does, 125 for what couldn't be asked at all, and 1 for a step that failed, whatever it was
/// about. An argument that was wrong is a usage error, and ends the command with 2 before any
/// step runs: it isn't this.
pub fn status_of(error: &Error, step: &Step) -> u8 {
    match error.code {
        ErrorCode::TimedOut if matches!(step, Step::Until { .. }) => TIMED_OUT,
        ErrorCode::NotRunning
        | ErrorCode::Protocol
        | ErrorCode::Unsupported
        | ErrorCode::Engine
        | ErrorCode::Limit => COULD_NOT_ASK,
        _ => 1,
    }
}

/// What one step does.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Look {
        options: LookOptions,
        /// `Some(None)` for a picture where screenshots go, `Some(Some(file))` for one in a file.
        image: Option<Option<PathBuf>>,
    },
    Click {
        target: Target,
        button: Button,
        count: u32,
    },
    Move {
        target: Target,
    },
    Drag {
        from: Target,
        to: Target,
        button: Button,
    },
    Scroll {
        at: Option<Target>,
        direction: Direction,
        notches: u32,
    },
    Focus {
        target: Target,
    },
    Set {
        target: Target,
        text: String,
    },
    Until {
        wait: Wait,
        timeout: Option<Duration>,
    },
    /// A command that isn't about elements: `desktop` runs it as it always did.
    Plain {
        command: String,
        words: Vec<String>,
    },
}

/// The words of a command line, in the steps that `--then` makes of them. A `--` ends what
/// `--then` reads in a step: what follows it is the step's own, as in `type`.
pub fn split_chain(words: &[String]) -> Vec<Vec<String>> {
    let mut steps = vec![Vec::new()];
    let mut literal = false;
    for word in words {
        if !literal && word == "--then" {
            steps.push(Vec::new());
            continue;
        }
        if word == "--" {
            literal = true;
        }
        steps.last_mut().expect("there is a step").push(word.clone());
    }
    steps
}

fn button_of(arguments: &Arguments) -> Button {
    if arguments.flag("right") {
        Button::Right
    } else if arguments.flag("middle") {
        Button::Middle
    } else {
        Button::Left
    }
}

/// Takes the words of the option `name` out of `words`: the next `count` of them, or those up
/// to the next option where `count` is `None`.
fn take_option(words: &mut Vec<String>, name: &str, count: Option<usize>) -> Result<Option<Vec<String>>> {
    let literal = words.iter().position(|word| word == "--").unwrap_or(words.len());
    let Some(at) = words[..literal]
        .iter()
        .position(|word| word == name || word.starts_with(&format!("{name}=")))
    else {
        return Ok(None);
    };
    let first = words.remove(at);
    let mut taken = Vec::new();
    if let Some((_, value)) = first.split_once('=') {
        taken.push(value.to_string());
    }
    match count {
        Some(count) => {
            while taken.len() < count {
                if at >= words.len() || words[at] == "--" {
                    return Err(invalid(format!("{name} takes {count} values.")));
                }
                taken.push(words.remove(at));
            }
        }
        None => {
            while at < words.len() && !words[at].starts_with("--") {
                taken.push(words.remove(at));
            }
        }
    }
    Ok(Some(taken))
}

fn target_of(words: &[String]) -> Result<Target> {
    Target::parse(words)
}

fn region_of(words: Vec<String>) -> Result<Rect> {
    let numbers: Option<Vec<i64>> = words
        .iter()
        .map(|word| {
            word.parse::<f64>()
                .ok()
                .filter(|number| number.is_finite())
                .map(|number| number.round() as i64)
        })
        .collect();
    match numbers.as_deref() {
        Some([x, y, width, height]) if *width > 0 && *height > 0 => Ok(Rect::new(*x, *y, *width, *height)),
        _ => Err(invalid(
            "--region takes the left, top, width and height, in points: --region 0 0 800 600.",
        )),
    }
}

/// A step from its words, without the machine's name.
pub fn parse(command: &str, words: &[String]) -> Result<Step> {
    match command {
        "look" => {
            let mut words = words.to_vec();
            let region = take_option(&mut words, "--region", Some(4))?
                .map(region_of)
                .transpose()?;
            // `--image` alone, or `--image=<file>`.
            let mut image_file = None;
            let mut image_asked = false;
            words.retain(|word| {
                if word == "--image" {
                    image_asked = true;
                    false
                } else if let Some(file) = word.strip_prefix("--image=") {
                    image_asked = true;
                    image_file = Some(PathBuf::from(file));
                    false
                } else {
                    true
                }
            });
            let arguments = Arguments::parse(&words, &["app"], &["changes", "all", "ocr"])?;
            arguments.nothing_else()?;
            if arguments.flag("all") && arguments.flag("app") {
                return Err(invalid("--all and --app are two ways to widen a look: use one."));
            }
            Ok(Step::Look {
                options: LookOptions {
                    application: arguments.value("app").filter(|app| !app.is_empty()),
                    all: arguments.flag("all"),
                    changes: arguments.flag("changes"),
                    ocr: arguments.flag("ocr"),
                    region,
                },
                image: image_asked.then_some(image_file),
            })
        }
        "click" => {
            let arguments = Arguments::parse(words, &["count"], &["right", "middle", "double"])?;
            let count = match arguments.number::<u32>("count")? {
                Some(count @ 1..=3) => count,
                Some(_) => return Err(invalid("--count is 1, 2 or 3.")),
                None if arguments.flag("double") => 2,
                None => 1,
            };
            let target = target_of(&arguments.positional)
                .map_err(|error| with_usage(error, "click <machine> <target>"))?;
            Ok(Step::Click {
                target,
                button: button_of(&arguments),
                count,
            })
        }
        "move" => {
            let arguments = Arguments::parse(words, &[], &[])?;
            Ok(Step::Move {
                target: target_of(&arguments.positional)
                    .map_err(|error| with_usage(error, "move <machine> <target>"))?,
            })
        }
        "drag" => {
            let mut words = words.to_vec();
            let to = take_option(&mut words, "--to", None)?;
            let arguments = Arguments::parse(&words, &[], &["right", "middle"])?;
            let button = button_of(&arguments);
            let numbers = |words: &[String]| words.iter().all(|word| word.parse::<f64>().is_ok());
            match (to, arguments.positional.as_slice()) {
                (Some(to), from) if !from.is_empty() && !to.is_empty() => Ok(Step::Drag {
                    from: target_of(from)?,
                    to: target_of(&to)?,
                    button,
                }),
                // The old form: drag <x> <y> <to x> <to y>.
                (None, all @ [_, _, _, _]) if numbers(all) => Ok(Step::Drag {
                    from: target_of(&all[..2])?,
                    to: target_of(&all[2..])?,
                    button,
                }),
                _ => Err(invalid(
                    "Say from where and to where: drag <machine> <target> --to <target>, or drag <machine> <x> <y> <to x> <to y>.",
                )),
            }
        }
        "scroll" => {
            let arguments = Arguments::parse(words, &[], &[])?;
            // [<target>] <direction> [<notches>]
            let words = &arguments.positional;
            let Some(at) = words.iter().position(|word| Direction::from_name(word).is_some()) else {
                return Err(invalid(
                    "Say which way: scroll <machine> [<target>] up|down|left|right [<notches>].",
                ));
            };
            let direction = Direction::from_name(&words[at]).expect("it was found");
            let notches = match &words[at + 1..] {
                [] => 3,
                [notches] => match notches.parse::<u32>() {
                    Ok(count @ 1..=100) => count,
                    _ => return Err(invalid("The notches are a number from 1 to 100.")),
                },
                _ => return Err(invalid("Say how many notches, once.")),
            };
            Ok(Step::Scroll {
                at: if at == 0 {
                    None
                } else {
                    Some(target_of(&words[..at])?)
                },
                direction,
                notches,
            })
        }
        "focus" => {
            let arguments = Arguments::parse(words, &[], &[])?;
            Ok(Step::Focus {
                target: target_of(&arguments.positional)
                    .map_err(|error| with_usage(error, "focus <machine> <target>"))?,
            })
        }
        "set" => {
            let arguments = Arguments::parse(words, &[], &[])?;
            let text: Vec<&str> = arguments
                .positional
                .iter()
                .skip(1)
                .chain(&arguments.rest)
                .map(String::as_str)
                .collect();
            let Some(target) = arguments.positional.first() else {
                return Err(invalid(
                    "Say what to set and to what: set <machine> <target> <text>.",
                ));
            };
            if arguments.positional.len() < 2 && arguments.rest.is_empty() {
                return Err(invalid(
                    "Say what to put in it: set <machine> <target> <text>. '' empties a field.",
                ));
            }
            Ok(Step::Set {
                target: target_of(std::slice::from_ref(target))?,
                text: text.join(" "),
            })
        }
        "until" => {
            let arguments = Arguments::parse(words, &["text", "gone", "id", "id-gone", "timeout"], &[])?;
            arguments.nothing_else()?;
            let waits: Vec<Wait> = [
                arguments.value("text").map(Wait::Text),
                arguments.value("gone").map(Wait::Gone),
                arguments.value("id").map(Wait::Id),
                arguments.value("id-gone").map(Wait::IdGone),
            ]
            .into_iter()
            .flatten()
            .collect();
            if waits.len() > 1 {
                return Err(invalid(
                    "Wait for --text, --gone, --id or --id-gone, one at a time.",
                ));
            }
            if matches!(waits.first(), Some(Wait::Text(word) | Wait::Gone(word) | Wait::Id(word) | Wait::IdGone(word)) if word.is_empty())
            {
                return Err(invalid("What to wait for must not be empty."));
            }
            let timeout = match arguments.value("timeout") {
                None => None,
                Some(seconds) => match seconds.parse::<f64>() {
                    Ok(seconds) if seconds.is_finite() && seconds >= 0.0 => {
                        Some(Duration::from_secs_f64(seconds))
                    }
                    _ => return Err(invalid("--timeout takes a number of seconds.")),
                },
            };
            Ok(Step::Until {
                wait: waits.into_iter().next().unwrap_or(Wait::Settle),
                timeout,
            })
        }
        "type" | "key" | "open" | "clipboard" | "screenshot" => {
            // What is wrong with the words is found before anything is done, not after.
            let arguments = Arguments::parse(words, &[], &[])?;
            let given = arguments.positional.len();
            let said = match command {
                "type" => given + arguments.rest.len() >= 1,
                "key" => given >= 1,
                "open" => given == 1,
                "screenshot" => given <= 1,
                _ => true,
            };
            if !said {
                return Err(invalid(match command {
                    "type" => "Say what to type: type <machine> <text>.",
                    "key" => "Say which keys: key <machine> Return, or ctrl+s.",
                    "open" => "Say what to open: an application, a file or a URL.",
                    _ => "A screenshot goes to one file.",
                }));
            }
            Ok(Step::Plain {
                command: command.to_string(),
                words: words.to_vec(),
            })
        }
        _ => Err(invalid(format!("\"{command}\" can't follow --then."))),
    }
}

fn with_usage(error: Error, usage: &str) -> Error {
    if error.code == ErrorCode::InvalidArgument {
        invalid(format!("{} Use: {usage}.", error.message))
    } else {
        error
    }
}

/// The steps and the machine they are for, from the words of a command: the machine is the
/// first word after the command, in the first step only.
pub fn parse_chain(command: &str, words: &[String]) -> Result<(String, Vec<(String, Step)>)> {
    let mut segments = split_chain(words).into_iter();
    let first = segments.next().expect("there is a first step");
    let machine = match first.first() {
        Some(machine) if !machine.starts_with("--") => machine.clone(),
        _ => return Err(invalid("Say which machine.")),
    };
    let mut steps = vec![(command.to_string(), parse(command, &first[1..])?)];
    for segment in segments {
        let Some((name, rest)) = segment.split_first() else {
            return Err(invalid("--then needs a command after it."));
        };
        steps.push((name.clone(), parse(name, rest)?));
    }
    // A picture on the standard output would be bytes in the middle of the text that the steps
    // print, or of the one document that --json is.
    if steps.len() > 1
        && steps.iter().any(|(_, step)| {
            matches!(step, Step::Plain { command, words } if command == "screenshot" && words.iter().any(|word| word == "-"))
        })
    {
        return Err(invalid(
            "screenshot - can't be one of several steps, as its picture would be mixed into what the others print. Name a file.",
        ));
    }
    Ok((machine, steps))
}

/// What a `look` line says of an element: `[12] button "Save" #settings-save 640,400 80x24`.
pub fn line(number: u32, entry: &Entry) -> String {
    let mut line = format!("[{number}] {}", entry.role);
    if let Some(name) = entry.name.as_deref().filter(|name| !name.is_empty()) {
        line += &format!(" \"{name}\"");
    }
    if let Some(value) = entry.value.as_deref().filter(|value| !value.is_empty()) {
        line += &format!(" =\"{value}\"");
    }
    if !entry.states.is_empty() {
        line += &format!(" {}", entry.states.join(" "));
    }
    if let Some(id) = entry.identifier.as_deref().filter(|id| !id.is_empty()) {
        line += &format!(" #{}", host::elements::shown_line(id, 240));
    }
    if let Some(frame) = entry.frame {
        line += &format!(" {},{} {}x{}", frame.x, frame.y, frame.width, frame.height);
    }
    line
}

/// An element as `--json` has it.
pub fn element_json(number: u32, entry: &Entry) -> Value {
    let frame = entry.frame;
    let mut object = json!({
        "number": number,
        "role": entry.role,
        "label": entry.name.as_deref().filter(|name| !name.is_empty()),
        "id": entry.identifier.as_deref().filter(|id| !id.is_empty()),
        "x": frame.map(|frame| frame.x),
        "y": frame.map(|frame| frame.y),
        "width": frame.map(|frame| frame.width),
        "height": frame.map(|frame| frame.height),
    });
    let map = object.as_object_mut().expect("an object");
    if let Some(value) = entry.value.as_deref().filter(|value| !value.is_empty()) {
        map.insert("value".into(), json!(value));
    }
    if !entry.states.is_empty() {
        map.insert("states".into(), json!(entry.states));
    }
    if !entry.application.is_empty() {
        map.insert("application".into(), json!(entry.application));
    }
    map.insert("depth".into(), json!(entry.depth));
    object
}

fn numbered_json(line: &Numbered) -> Value {
    element_json(line.number, &line.entry)
}

fn scale_text(scale: f64) -> String {
    if scale > 1.0 {
        if scale == scale.round() {
            format!(" ({}x)", scale as u64)
        } else {
            format!(" ({scale:.2}x)")
        }
    } else {
        String::new()
    }
}

/// A look as text: a line for the screen, one for its applications, one for each element.
pub fn look_text(machine: &str, system: &str, screen: &Screen, found: &Found, changes: bool) -> Vec<String> {
    let area = screen.points();
    let mut lines = vec![format!(
        "{machine} · {system} · screen {}x{}{} · look {}",
        area.width,
        area.height,
        scale_text(screen.scale),
        found.sequence
    )];
    if !found.applications.is_empty() {
        let shown: Vec<String> = found
            .applications
            .iter()
            .map(|name| {
                if found.front.as_deref() == Some(name) {
                    format!("{name}*")
                } else {
                    name.clone()
                }
            })
            .collect();
        lines.push(format!("apps: {}", shown.join(", ")));
    }
    lines.extend(found.notes.iter().map(|note| format!("note: {note}")));
    if changes {
        for shown in &found.elements {
            let mark = if found.changed.contains(&shown.number) {
                "~"
            } else {
                "+"
            };
            lines.push(format!("{mark} {}", line(shown.number, &shown.entry)));
        }
        for gone in &found.removed {
            lines.push(format!("- {}", line(gone.number, &gone.entry)));
        }
        if found.elements.is_empty() && found.removed.is_empty() {
            lines.push("no changes".into());
        }
    } else {
        lines.extend(
            found
                .elements
                .iter()
                .map(|shown| line(shown.number, &shown.entry)),
        );
        if found.elements.is_empty() {
            lines.push("nothing to read: add --image to see the screen, or --ocr to read its pixels".into());
        }
    }
    if found.omitted > 0 {
        lines.push(format!(
            "… {} more: narrow it with --app, or see them with --all",
            found.omitted
        ));
    }
    lines
}

/// A look as `--json` has it.
pub fn look_json(
    machine: &str,
    system: &str,
    screen: &Screen,
    found: &Found,
    image: Option<&std::path::Path>,
    changes: bool,
) -> Value {
    let area = screen.points();
    let mut object = json!({
        "machine": machine,
        "system": system,
        "width": area.width,
        "height": area.height,
        "scale": screen.scale,
        "sequence": found.sequence,
        "applications": found.applications,
        "front": found.front,
        "elements": found.elements.iter().map(numbered_json).collect::<Vec<_>>(),
    });
    let map = object.as_object_mut().expect("an object");
    if changes {
        map.insert(
            "removed".into(),
            json!(found.removed.iter().map(numbered_json).collect::<Vec<_>>()),
        );
        map.insert("changed".into(), json!(found.changed));
    }
    if found.omitted > 0 {
        map.insert("omitted".into(), json!(found.omitted));
    }
    if !found.notes.is_empty() {
        map.insert("notes".into(), json!(found.notes));
    }
    if let Some(image) = image {
        map.insert("image".into(), json!(image));
    }
    object
}

/// What an element is called in a sentence: `button “Save” [12]`.
fn named(acted: &Acted) -> Option<String> {
    let entry = acted.entry.as_ref()?;
    let label = entry
        .name
        .as_deref()
        .filter(|name| !name.is_empty())
        .map(|name| format!(" “{}”", host::elements::shown_line(name, 60)));
    Some(format!(
        "{}{}{}",
        entry.role,
        label.unwrap_or_default(),
        acted
            .number
            .map(|number| format!(" [{number}]"))
            .unwrap_or_default()
    ))
}

fn acted_json(acted: &Acted) -> Option<Value> {
    let entry = acted.entry.as_ref()?;
    Some(element_json(acted.number.unwrap_or(0), entry))
}

fn place_json(place: Option<(f64, f64)>) -> Value {
    match place {
        Some((x, y)) => json!([x, y]),
        None => Value::Null,
    }
}

/// The machine's system as a word.
fn system_of(host: &Host, machine: &str) -> String {
    host.machine(machine).map_or_else(
        |_| String::new(),
        |machine| {
            match machine.os {
                host::GuestOs::Linux => "Linux",
                host::GuestOs::Macos => "macOS",
                host::GuestOs::Windows => "Windows",
            }
            .to_string()
        },
    )
}

/// What a running chain holds: one host, and the machine's session once a step wants it.
struct Run<'a> {
    host: &'a Host,
    machine: String,
    session: Option<Session<'a>>,
    /// Opening the machine's session failed: it couldn't be asked.
    unreachable: bool,
    json: bool,
}

impl<'a> Run<'a> {
    fn session(&mut self) -> Result<&mut Session<'a>> {
        if self.session.is_none() {
            match self.host.session(&self.machine) {
                Ok(session) => self.session = Some(session),
                Err(error) => {
                    self.unreachable = true;
                    return Err(error);
                }
            }
        }
        Ok(self.session.as_mut().expect("it was just opened"))
    }

    fn say(&self, text: impl AsRef<str>) {
        if !self.json {
            println!("{}", plain(text.as_ref()));
        }
    }

    /// What a step says on the error output while it takes long: a wait at once, as it is for a
    /// time; the others once they have taken more than a moment, as the first read of a desktop
    /// does after the guest's agent was updated, or the reader on Windows was made.
    fn slow(&self, step: &Step) -> Option<crate::ui::Slow> {
        let (after, what) = match step {
            Step::Until { wait, timeout } => {
                let seconds = timeout.unwrap_or_else(|| wait.default_timeout()).as_secs();
                (
                    Duration::from_millis(500),
                    format!("Waiting up to {seconds} s for {}", wait.describe()),
                )
            }
            Step::Look { .. } | Step::Click { .. } | Step::Move { .. } | Step::Drag { .. } => (
                Duration::from_secs(2),
                format!(
                    "Reading {}'s desktop, which takes longer the first time after an update",
                    self.machine
                ),
            ),
            Step::Scroll { .. } | Step::Focus { .. } | Step::Set { .. } => (
                Duration::from_secs(2),
                format!("Working {}'s desktop", self.machine),
            ),
            Step::Plain { .. } => return None,
        };
        crate::ui::Slow::after(self.json, after, what)
    }

    fn step(&mut self, step: &Step) -> Result<Value> {
        let _slow = self.slow(step);
        match step {
            Step::Look { options, image } => {
                let Looked {
                    found,
                    screen,
                    picture,
                } = self.session()?.look(options, image.is_some())?;
                let system = system_of(self.host, &self.machine);
                let path = match (image, picture) {
                    (Some(file), Some(picture)) => {
                        let path = match file {
                            Some(file) => file.clone(),
                            None => desktop::default_path(&self.machine)?,
                        };
                        desktop::write_whole(&path, &picture.in_points().png)?;
                        Some(path)
                    }
                    _ => None,
                };
                if !self.json {
                    for line in look_text(&self.machine, &system, &screen, &found, options.changes) {
                        println!("{}", plain(&line));
                    }
                    if let Some(path) = &path {
                        println!("image: {}", path.display());
                    }
                }
                Ok(look_json(
                    &self.machine,
                    &system,
                    &screen,
                    &found,
                    path.as_deref(),
                    options.changes,
                ))
            }
            Step::Click {
                target,
                button,
                count,
            } => {
                let acted = self.session()?.click(target, *button, *count)?;
                self.said("Clicked", &acted);
                Ok(with_element(
                    json!({ "clicked": place_json(acted.place) }),
                    &acted,
                ))
            }
            Step::Move { target } => {
                let acted = self.session()?.move_to(target)?;
                self.said("Moved to", &acted);
                Ok(with_element(json!({ "moved": place_json(acted.place) }), &acted))
            }
            Step::Drag { from, to, button } => {
                let (start, end) = self.session()?.drag(from, to, *button)?;
                self.said("Dragged to", &end);
                let mut result =
                    json!({ "dragged": { "from": place_json(start.place), "to": place_json(end.place) } });
                if let Some(element) = acted_json(&start) {
                    result["from"] = element;
                }
                if let Some(element) = acted_json(&end) {
                    result["to"] = element;
                }
                Ok(result)
            }
            Step::Scroll {
                at,
                direction,
                notches,
            } => {
                let acted = self.session()?.scroll(at.as_ref(), *direction, *notches)?;
                Ok(with_element(
                    json!({ "scrolled": direction, "notches": notches }),
                    &acted,
                ))
            }
            Step::Focus { target } => {
                let acted = self.session()?.focus(target)?;
                self.said("Gave the keyboard to", &acted);
                Ok(with_element(
                    json!({ "focused": place_json(acted.place) }),
                    &acted,
                ))
            }
            Step::Set { target, text } => {
                let acted = self.session()?.set(target, text)?;
                self.said("Set", &acted);
                let mut result = with_element(json!({ "set": text.chars().count() }), &acted);
                if let Some(note) = &acted.note {
                    self.say(note);
                    result["note"] = json!(note);
                }
                Ok(result)
            }
            Step::Until { wait, timeout } => {
                let timeout = timeout.unwrap_or_else(|| wait.default_timeout());
                let waited = self.session()?.until(wait, timeout)?;
                if !waited.met {
                    return Err(Error::new(ErrorCode::TimedOut, waited.message));
                }
                self.say(&waited.message);
                Ok(
                    json!({ "until": waited.message, "seconds": (waited.took.as_secs_f64() * 10.0).round() / 10.0 }),
                )
            }
            Step::Plain { command, words } => {
                // A Mac opens no menu for a Return, which a person means by it where a pop-up
                // button or a menu bar item has the keyboard: its agent opens it.
                if command == "key"
                    && is_return(words)
                    && self
                        .session()
                        .and_then(|session| session.show_menu())
                        .unwrap_or(false)
                {
                    self.say("Opened the menu of what has the keyboard.");
                    return Ok(json!({ "pressed": words, "opened": "menu" }));
                }
                let mut all = vec![self.machine.clone()];
                all.extend(words.iter().cloned());
                let done = desktop::run(command, &all, self.json)?;
                // What was typed or pressed or opened shows on the screen a moment later, which
                // a look that follows in the chain waits for.
                // A step that ran isn't failed by a session that can't be opened to say so.
                if command != "screenshot"
                    && let Ok(session) = self.session()
                {
                    session.acted();
                }
                Ok(done.result)
            }
        }
    }

    fn said(&self, what: &str, acted: &Acted) {
        if let Some(named) = named(acted) {
            self.say(format!("{what} {named}."));
        }
    }
}

/// Whether the words of a `key` step are a Return on its own, with no modifier.
pub fn is_return(words: &[String]) -> bool {
    matches!(words, [key] if ["return", "enter"].contains(&key.to_lowercase().as_str()))
}

fn with_element(mut result: Value, acted: &Acted) -> Value {
    if let Some(element) = acted_json(acted) {
        result["element"] = element;
    }
    result
}

/// Runs a command of the screen, and every `--then` after it.
pub fn run(command: &str, words: &[String], json: bool) -> Result<Done> {
    let (machine, steps) = parse_chain(command, words)?;
    let chained = steps.len() > 1;
    let host = match Host::open() {
        Ok(host) => host,
        Err(error) => return Ok(failed(&error, Vec::new(), None, json, chained, COULD_NOT_ASK)),
    };
    // A machine that isn't there can't be asked, whatever the step: the steps' own not-found
    // is about something on its screen.
    if let Err(error) = host.machine(&machine) {
        return Ok(refused(&error, json, chained));
    }
    let mut running = Run {
        host: &host,
        machine,
        session: None,
        unreachable: false,
        json,
    };
    let mut done = Vec::new();
    for (index, (name, step)) in steps.iter().enumerate() {
        match running.step(step) {
            Ok(mut result) => {
                if chained {
                    result["command"] = json!(name);
                }
                done.push(result);
            }
            Err(error) => {
                let status = if running.unreachable {
                    COULD_NOT_ASK
                } else {
                    status_of(&error, step)
                };
                return Ok(failed(&error, done, Some(index), json, chained, status));
            }
        }
    }
    if chained {
        Ok(json!({ "steps": done }).into())
    } else {
        Ok(done.pop().unwrap_or(Value::Null).into())
    }
}

/// How a command ends that couldn't ask the machine at all, as a machine that doesn't exist.
pub fn refused(error: &Error, json: bool, chained: bool) -> Done {
    failed(
        error,
        Vec::new(),
        chained.then_some(0),
        json,
        chained,
        COULD_NOT_ASK,
    )
}

/// How a command ends that didn't: the error, and what the steps before it did.
fn failed(error: &Error, done: Vec<Value>, at: Option<usize>, json: bool, chained: bool, status: u8) -> Done {
    if !json {
        crate::ui::error(&error.message);
    }
    let result = if chained {
        json!({ "steps": done, "failed": at, "error": error })
    } else {
        json!({ "error": error })
    };
    Done { result, status }
}

#[cfg(test)]
mod tests;
