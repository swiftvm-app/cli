//! A machine made from the image of an installed Windows is that Windows, with its account and
//! its files, started as another computer. The disc that the host starts it with says which: the
//! machine's ID, and the name for the computer. The first time the agent runs for an ID, it
//! renames the computer, which Windows takes up when it restarts, and gives it a new machine GUID.
//! It notes the ID, and does nothing for it again.
//!
//! The Windows SID is the one of the machine that the image was saved from, as with any copy of a
//! disk that Sysprep hasn't been run on. It matters only when computers join a domain.

/// What the disc says.
#[derive(Debug, PartialEq, Eq)]
pub struct Identity {
    /// The machine's ID, which no other machine has.
    pub instance: String,
    pub computer_name: String,
}

impl Identity {
    /// The name of the file on the disc.
    pub fn file_name() -> String {
        format!("{}-identity.json", proto::NAME)
    }

    /// What the disc holds, or nothing if it isn't an identity that can be used: a name that
    /// Windows takes for a computer's, and an ID of plain characters.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let said: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        let identity = Self {
            instance: said.get("instance")?.as_str()?.to_owned(),
            computer_name: said.get("computer_name")?.as_str()?.to_owned(),
        };
        let name_ok = (1..=15).contains(&identity.computer_name.len())
            && identity
                .computer_name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && !identity.computer_name.bytes().all(|byte| byte.is_ascii_digit());
        let instance_ok = !identity.instance.is_empty()
            && identity.instance.len() <= 64
            && identity.instance.bytes().all(|byte| byte.is_ascii_alphanumeric());
        (name_ok && instance_ok).then_some(identity)
    }

    /// What is to be done, given the ID that was noted last and the computer's name now.
    pub fn plan(&self, noted: Option<&str>, name_now: &str) -> Plan {
        if noted.map(str::trim) == Some(self.instance.as_str()) {
            return Plan::Nothing;
        }
        if name_now.eq_ignore_ascii_case(&self.computer_name) {
            Plan::NewGuid
        } else {
            Plan::Rename
        }
    }
}

/// What to do for an identity.
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// This machine has been set up already.
    Nothing,
    /// Another machine, with the name it should have: only a new machine GUID.
    NewGuid,
    /// Another machine: a new name, which takes a restart, and a new machine GUID.
    Rename,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_identity_is_taken() {
        let good = br#"{"instance":"0123abcd","computer_name":"dev-1"}"#;
        assert_eq!(
            Identity::parse(good),
            Some(Identity {
                instance: "0123abcd".into(),
                computer_name: "dev-1".into()
            })
        );
        for bad in [
            &br#"{"instance":"a","computer_name":"a b"}"#[..],
            br#"{"instance":"a","computer_name":"a'; calc"}"#,
            br#"{"instance":"a","computer_name":"123"}"#,
            br#"{"instance":"a","computer_name":"sixteen-letters-"}"#,
            br#"{"instance":"","computer_name":"a"}"#,
            br#"{"instance":"a/b","computer_name":"a"}"#,
            b"not json",
        ] {
            assert_eq!(Identity::parse(bad), None, "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn a_machine_is_set_up_once_for_its_id() {
        let identity = Identity::parse(br#"{"instance":"abc","computer_name":"dev"}"#).unwrap();
        assert_eq!(identity.plan(Some("abc\n"), "other"), Plan::Nothing);
        assert_eq!(identity.plan(None, "WIN-OLD"), Plan::Rename);
        assert_eq!(identity.plan(Some("old"), "WIN-OLD"), Plan::Rename);
        // Renamed and restarted, with the ID not noted yet, which only the GUID is left for.
        assert_eq!(identity.plan(Some("old"), "DEV"), Plan::NewGuid);
    }
}
