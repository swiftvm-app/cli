//! `skill install`: the agent skill that comes with this program, which has every project on a
//! computer make its machines from shared base images. Its files are in `skills/svm` of the
//! repository and in the program itself, so that the skill a computer has is the one of the
//! program it runs.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use host::{Error, ErrorCode, NAME, Result};
use serde_json::json;

use crate::{Arguments, Done, invalid, ui};

/// The skill's files: where each goes in the skill's folder, what it holds, and whether it runs.
const FILES: &[(&str, &str, bool)] = &[
    ("SKILL.md", include_str!("../../../skills/svm/SKILL.md"), false),
    ("README.md", include_str!("../../../skills/svm/README.md"), false),
    (
        "scripts/svm-vms",
        include_str!("../../../skills/svm/scripts/svm-vms"),
        true,
    ),
    (
        "templates/vm",
        include_str!("../../../skills/svm/templates/vm"),
        true,
    ),
    (
        "provision/linux.sh",
        include_str!("../../../skills/svm/provision/linux.sh"),
        true,
    ),
    (
        "provision/macos.sh",
        include_str!("../../../skills/svm/provision/macos.sh"),
        true,
    ),
    (
        "provision/windows.ps1",
        include_str!("../../../skills/svm/provision/windows.ps1"),
        false,
    ),
];

/// The file in an installed skill that says which version of the program wrote it.
const VERSION_FILE: &str = "VERSION";

/// Where agents look for skills, under a home folder or a repository: the skill is written to the
/// first, and the second links to it.
const SKILLS: &str = ".agents/skills";
const LINKED: &str = ".claude/skills";

fn io(doing: &str, path: &Path, error: std::io::Error) -> Error {
    Error::new(
        ErrorCode::Io,
        format!("Couldn't {doing} {}: {error}.", path.display()),
    )
}

/// `skill <action>`.
pub fn run(words: &[String], json: bool) -> Result<Done> {
    let Some((action, words)) = words.split_first() else {
        return Err(invalid("Say what to do with the skill: install."));
    };
    match action.as_str() {
        "install" => {
            let arguments = Arguments::parse(words, &["to"], &["project"])?;
            arguments.nothing_else()?;
            let installed = match (arguments.value("to"), arguments.flag("project")) {
                (Some(_), true) => return Err(invalid("Give --to or --project, not both.")),
                (Some(folder), false) => install(&absolute(Path::new(&folder))?, None)?,
                (None, project) => {
                    let base = if project { repository()? } else { home()? };
                    install(&base.join(SKILLS).join(NAME), Some(&base.join(LINKED).join(NAME)))?
                }
            };
            ui::success(json, installed.message());
            Ok(json!({ "skill": installed.json() }).into())
        }
        other => Err(invalid(format!(
            "The skill has no action \"{other}\". `{NAME} help skill` lists them."
        ))),
    }
}

fn absolute(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::env::current_dir()
        .map(|current| current.join(path))
        .map_err(|error| io("find", Path::new("the current folder"), error))
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            Error::new(
                ErrorCode::Io,
                "HOME isn't set, so there is no home folder to install into.",
            )
        })
}

/// The top of the git repository that the current folder is in, or the current folder.
fn repository() -> Result<PathBuf> {
    let top = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|top| PathBuf::from(top.trim_end()));
    match top {
        Some(top) => Ok(top),
        None => absolute(Path::new(".")),
    }
}

/// What an installation did.
#[derive(Debug, PartialEq)]
struct Installed {
    path: PathBuf,
    link: Option<PathBuf>,
    /// The version that was there before, if a skill was.
    previous: Option<String>,
}

impl Installed {
    fn message(&self) -> String {
        let version = env!("CARGO_PKG_VERSION");
        let mut message = match &self.previous {
            Some(previous) if previous == version => {
                format!(
                    "Wrote the {NAME} skill {version} again in {}",
                    self.path.display()
                )
            }
            Some(previous) => format!(
                "Updated the {NAME} skill from {previous} to {version} in {}",
                self.path.display()
            ),
            None => format!("Installed the {NAME} skill {version} in {}", self.path.display()),
        };
        if let Some(link) = &self.link {
            message.push_str(&format!(", linked from {}", link.display()));
        }
        message.push('.');
        message
    }

    fn json(&self) -> serde_json::Value {
        json!({
            "path": self.path,
            "link": self.link,
            "version": env!("CARGO_PKG_VERSION"),
            "previous": self.previous,
        })
    }
}

/// What is at `path`: nothing, a link, this skill (with the version that wrote it, if it says),
/// or something else, which is never replaced.
enum Found {
    Nothing,
    Link,
    Skill(Option<String>),
    Other,
}

fn found(path: &Path) -> Found {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Found::Nothing;
    };
    if metadata.file_type().is_symlink() {
        return Found::Link;
    }
    let is_skill = metadata.is_dir()
        && fs::read_to_string(path.join("SKILL.md")).is_ok_and(|text| {
            text.lines()
                .skip(1)
                .take_while(|line| *line != "---")
                .any(|line| line.trim() == format!("name: {NAME}"))
        });
    if !is_skill {
        return Found::Other;
    }
    let version = fs::read_to_string(path.join(VERSION_FILE))
        .ok()
        .map(|version| version.trim().to_string())
        .filter(|version| !version.is_empty());
    Found::Skill(version)
}

/// Takes away a link, or a skill of this name, so that the new one can take its place.
fn clear(path: &Path) -> Result<Option<String>> {
    match found(path) {
        Found::Nothing => Ok(None),
        Found::Link => fs::remove_file(path)
            .map(|()| None)
            .map_err(|error| io("remove the link", path, error)),
        Found::Skill(version) => fs::remove_dir_all(path)
            .map(|()| Some(version.unwrap_or_else(|| "an earlier version".into())))
            .map_err(|error| io("remove the old skill in", path, error)),
        Found::Other => Err(Error::new(
            ErrorCode::AlreadyExists,
            format!(
                "{} holds something other than the {NAME} skill. Move it away, or install elsewhere with --to.",
                path.display()
            ),
        )),
    }
}

/// Writes the skill to `path`, replacing a skill or link that is there, and links `link` to it.
/// The files are written beside it first, so that a failure leaves what was there.
fn install(path: &Path, link: Option<&Path>) -> Result<Installed> {
    if let Some(link) = link
        && matches!(found(link), Found::Other)
    {
        clear(link)?;
    }
    if matches!(found(path), Found::Other) {
        clear(path)?;
    }
    let parent = path
        .parent()
        .ok_or_else(|| invalid(format!("{} can't hold a skill.", path.display())))?;
    fs::create_dir_all(parent).map_err(|error| io("create", parent, error))?;
    let partial = parent.join(format!(".{NAME}-skill-{}", std::process::id()));
    if partial.exists() {
        fs::remove_dir_all(&partial).map_err(|error| io("remove", &partial, error))?;
    }
    let written = write(&partial);
    if let Err(error) = written {
        _ = fs::remove_dir_all(&partial);
        return Err(error);
    }
    let previous = clear(path)?;
    fs::rename(&partial, path).map_err(|error| io("move the skill to", path, error))?;

    let link = match link {
        None => None,
        Some(link) => {
            clear(link)?;
            let folder = link
                .parent()
                .ok_or_else(|| invalid(format!("{} can't hold a link.", link.display())))?;
            fs::create_dir_all(folder).map_err(|error| io("create", folder, error))?;
            symlink(relative(folder, path), link).map_err(|error| io("link", link, error))?;
            Some(link.to_path_buf())
        }
    };
    Ok(Installed {
        path: path.to_path_buf(),
        link,
        previous,
    })
}

fn write(folder: &Path) -> Result<()> {
    for (name, text, runs) in FILES {
        let file = folder.join(name);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).map_err(|error| io("create", parent, error))?;
        }
        fs::write(&file, text).map_err(|error| io("write", &file, error))?;
        let mode = if *runs { 0o755 } else { 0o644 };
        fs::set_permissions(&file, fs::Permissions::from_mode(mode))
            .map_err(|error| io("set the permissions of", &file, error))?;
    }
    let version = folder.join(VERSION_FILE);
    fs::write(&version, format!("{}\n", env!("CARGO_PKG_VERSION")))
        .map_err(|error| io("write", &version, error))
}

/// `to` as seen from `from`, so that a link in a repository holds wherever it is checked out.
fn relative(from: &Path, to: &Path) -> PathBuf {
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let shared = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut path = PathBuf::new();
    for _ in shared..from.len() {
        path.push("..");
    }
    for component in &to[shared..] {
        path.push(component);
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(test: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("skill-{test}-{}", std::process::id()));
        _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn the_skill_is_written_whole_and_linked_where_agents_look() {
        let base = scratch("install");
        let path = base.join(SKILLS).join(NAME);
        let link = base.join(LINKED).join(NAME);
        let installed = install(&path, Some(&link)).unwrap();
        assert_eq!(installed.previous, None);

        for (name, text, runs) in FILES {
            let file = path.join(name);
            assert_eq!(fs::read_to_string(&file).unwrap(), *text);
            let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o111;
            assert_eq!(mode != 0, *runs, "{name}");
        }
        assert_eq!(
            fs::read_link(&link).unwrap(),
            Path::new("../../.agents/skills").join(NAME)
        );
        assert_eq!(
            fs::read_to_string(link.join("SKILL.md")).unwrap(),
            FILES[0].1,
            "the link reaches the skill"
        );
        _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn installing_again_replaces_the_skill_and_says_what_was_there() {
        let base = scratch("update");
        let path = base.join(NAME);
        install(&path, None).unwrap();
        fs::write(path.join(VERSION_FILE), "0.1.0\n").unwrap();
        fs::write(path.join("stale.txt"), "from the old skill").unwrap();

        let installed = install(&path, None).unwrap();
        assert_eq!(installed.previous.as_deref(), Some("0.1.0"));
        assert!(!path.join("stale.txt").exists(), "files of the old skill go");
        assert_eq!(
            fs::read_to_string(path.join(VERSION_FILE)).unwrap().trim(),
            env!("CARGO_PKG_VERSION")
        );
        _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_folder_that_isnt_the_skill_is_left_alone() {
        let base = scratch("other");
        let path = base.join(NAME);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("SKILL.md"), "---\nname: something-else\n---\n").unwrap();

        let error = install(&path, None).unwrap_err();
        assert_eq!(error.code, ErrorCode::AlreadyExists);
        assert_eq!(
            fs::read_to_string(path.join("SKILL.md")).unwrap(),
            "---\nname: something-else\n---\n"
        );

        let link = base.join("link");
        fs::write(&link, "a file of someone's").unwrap();
        let error = install(&base.join("skill"), Some(&link)).unwrap_err();
        assert_eq!(error.code, ErrorCode::AlreadyExists);
        assert_eq!(fs::read_to_string(&link).unwrap(), "a file of someone's");
        assert!(
            !base.join("skill").exists(),
            "nothing is written when the link can't be"
        );
        _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_link_to_an_older_copy_is_replaced() {
        let base = scratch("relink");
        let old = base.join("old");
        install(&old, None).unwrap();
        let link = base.join(LINKED).join(NAME);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&old, &link).unwrap();

        let path = base.join(SKILLS).join(NAME);
        install(&path, Some(&link)).unwrap();
        assert_eq!(
            fs::read_link(&link).unwrap(),
            Path::new("../../.agents/skills").join(NAME)
        );
        assert!(
            old.join("SKILL.md").exists(),
            "what the old link pointed to stays"
        );
        _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn the_skill_is_named_after_the_program() {
        assert!(FILES[0].1.lines().any(|line| line == format!("name: {NAME}")));
    }
}
