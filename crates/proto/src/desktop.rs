//! What a guest's agent says of its desktop: the parts of the screen, as the guest's
//! accessibility tells them (AX on macOS, UI Automation on Windows, AT-SPI on Linux).
//!
//! The three say the same in the same words, whatever the system calls things: the host makes
//! of them the numbered list that `look` shows.
//!
//! Places are in points, which are the unit that a person clicks in: a pixel of the guest's
//! screen where it draws one for each, and several where it draws sharper than it counts, as a
//! Retina Mac does. Their origin is the top left of the main display.

use serde::{Deserialize, Serialize};

/// What [`Job::Elements`](crate::agent::Job::Elements) answers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tree {
    /// The applications with windows on the desktop, and the desktop's own, such as the Dock.
    pub applications: Vec<Part>,
    /// The guest left parts out: it has more than it tells.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Said to whoever asked: what couldn't be read, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// One part of the screen, with what it holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    /// What the agent finds it by again, in [`Act`](crate::agent::Act). It changes with every
    /// reading, and means nothing outside the one it came from.
    pub id: String,
    /// What its author calls it: `AXIdentifier`, `AutomationId`, or AT-SPI's `AccessibleId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    /// As the system says it: `AXButton`, `Button`, `push button`.
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// What it holds: a field's text, the number a slider is at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Among `active` (an application, or a window, that is in front), `focused`, `selected`,
    /// `checked`, `disabled`, `expanded`, `pressed`, `editable` and `secure` (a password's field).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    /// Its left, top, width and height in points. Left out when the guest doesn't say where it
    /// is, as Wayland doesn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[i64; 4]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Part>,
}

/// What [`Job::Trust`](crate::agent::Job::Trust) answers: whether the agent may do what the
/// desktop commands need of it, which only a Mac asks for. While nobody has allowed it, it
/// can't read the parts of the desktop, so what the host needs to turn the switch on itself is
/// told here, from what a Mac says of its windows without asking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trusted {
    /// Reading the parts of the desktop, and acting on them.
    pub accessibility: bool,
    /// The window of System Settings, if it is open: its left, top, width and height in points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<[i64; 4]>,
    /// A question that wants the account's password is on the screen, and is what is in front:
    /// the window of the system's own program for it (SecurityAgent, authorizationhost or
    /// coreautha).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sheet: bool,
    /// A window of the settings that is smaller than theirs, and in front of it, where it is:
    /// possibly a question for a password, which a window of the settings can't be known to be
    /// by what this sees of it. The host looks at what it shows before it types anything there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<[i64; 4]>,
    /// What is in front on the screen is the login window. `None` for an agent that doesn't say,
    /// which is too old to be told where a password is typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_window: Option<bool>,
    /// The size of the main display in points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<[i64; 2]>,
    /// Someone is logged in at the guest's screen, and the agent's helper in their session
    /// answers: without that the desktop can't be read, whatever has been allowed.
    #[serde(default)]
    pub session: bool,
    /// Someone is logged in at the guest's screen, whether or not the helper answers. Where it
    /// is false and `session` is too, the screen shows the login window. An agent that says
    /// nothing of it is taken to have `session` for its answer.
    #[serde(default)]
    pub logged_in: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_is_what_the_guests_say() {
        let said = r#"{"applications":[{"id":"1","role":"AXApplication","name":"TextEdit","states":["active"],
            "children":[{"id":"1.1","identifier":"save","role":"AXButton","name":"Save","bounds":[640,400,80,24]}]}],
            "future":true}"#;
        let tree: Tree = serde_json::from_str(said).unwrap();
        let button = &tree.applications[0].children[0];
        assert_eq!(button.identifier.as_deref(), Some("save"));
        assert_eq!(button.bounds, Some([640, 400, 80, 24]));
        assert!(!tree.truncated);
        let again = serde_json::to_string(&tree).unwrap();
        assert!(!again.contains("description") && !again.contains("truncated"));
    }
}
