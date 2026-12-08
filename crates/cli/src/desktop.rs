//! The commands that see and work a guest's desktop by its pixels and its keyboard: `vnc`,
//! `screenshot`, `type`, `key`, `open` and `clipboard`. What is worked by an element is in `screen`.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use host::{Error, ErrorCode, Host, Result};
use serde_json::json;

use crate::{Arguments, Done, invalid, plain};

/// The machine, and the words after it.
fn machine_and(arguments: &Arguments) -> Result<(&str, &[String])> {
    match arguments.positional.split_first() {
        Some((name, rest)) => Ok((name, rest)),
        None => Err(invalid("Say which machine.")),
    }
}

/// The time now as `20261124-153102`, in this computer's time zone.
pub(crate) fn stamp() -> String {
    // Safety: time and localtime_r only write to what they are given.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut local: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut local);
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            local.tm_year + 1900,
            local.tm_mon + 1,
            local.tm_mday,
            local.tm_hour,
            local.tm_min,
            local.tm_sec
        )
    }
}

/// Where a screenshot goes when nobody said: the runtime folder.
pub(crate) fn default_path(machine: &str) -> Result<PathBuf> {
    Ok(host::runtime_directory()?.join(format!("{machine}-{}.png", stamp())))
}

/// Writes `bytes` to `path` whole or not at all.
pub(crate) fn write_whole(path: &Path, bytes: &[u8]) -> Result<()> {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    let partial = path.with_file_name(format!(".{file_name}.{}", std::process::id()));
    std::fs::write(&partial, bytes)
        .and_then(|()| std::fs::rename(&partial, path))
        .map_err(|error| {
            _ = std::fs::remove_file(&partial);
            Error::new(
                ErrorCode::Io,
                format!("Couldn't write {}: {error}.", path.display()),
            )
        })
}

pub fn run(command: &str, words: &[String], json: bool) -> Result<Done> {
    let say = |text: String| {
        if !json {
            println!("{text}");
        }
    };
    let host = Host::open()?;
    match command {
        "vnc" => {
            let arguments = Arguments::parse(words, &[], &[])?;
            let name = arguments.subject("machine")?;
            let socket = host.vnc_socket(name)?;
            say(socket.display().to_string());
            Ok(json!({ "socket": socket }).into())
        }
        "screenshot" => {
            let arguments = Arguments::parse(words, &[], &[])?;
            let (name, rest) = machine_and(&arguments)?;
            let file = match rest {
                [] => None,
                [file] => Some(file.as_str()),
                _ => return Err(invalid("A screenshot goes to one file.")),
            };
            if file == Some("-") && std::io::stdout().is_terminal() {
                return Err(invalid(
                    "The picture would go to the terminal. Send it to a file or a program: screenshot <machine> - > file.png.",
                ));
            }
            let picture = host.screenshot(name)?;
            if file == Some("-") {
                let mut output = std::io::stdout().lock();
                output
                    .write_all(&picture.png)
                    .and_then(|()| output.flush())
                    .map_err(|error| {
                        Error::new(ErrorCode::Io, format!("Couldn't write the picture: {error}."))
                    })?;
                return Ok(serde_json::Value::Null.into());
            }
            let path = match file {
                Some(file) => PathBuf::from(file),
                None => default_path(name)?,
            };
            write_whole(&path, &picture.png)?;
            say(path.display().to_string());
            Ok(json!({ "path": path, "width": picture.width, "height": picture.height, "scale": picture.scale }).into())
        }
        "type" => {
            let arguments = Arguments::parse(words, &[], &[])?;
            let (name, rest) = machine_and(&arguments)?;
            // What follows `--` is typed too, for text that starts with one.
            let text: Vec<&str> = rest.iter().chain(&arguments.rest).map(String::as_str).collect();
            if text.is_empty() {
                return Err(invalid("Say what to type: type <machine> <text>."));
            }
            host.type_text(name, &text.join(" "))?;
            Ok(json!({ "typed": text.join(" ").chars().count() }).into())
        }
        "key" => {
            let arguments = Arguments::parse(words, &[], &[])?;
            let (name, keys) = machine_and(&arguments)?;
            if keys.is_empty() {
                return Err(invalid("Say which keys: key <machine> Return, or ctrl+s."));
            }
            host.press_keys(name, keys)?;
            Ok(json!({ "pressed": keys }).into())
        }
        "open" => {
            let arguments = Arguments::parse(words, &[], &[])?;
            let (name, rest) = machine_and(&arguments)?;
            let [what] = rest else {
                return Err(invalid("Say what to open: an application, a file or a URL."));
            };
            host.open_in_guest(name, what)?;
            crate::ui::success(json, format!("Opened {what}."));
            Ok(json!({ "opened": what }).into())
        }
        "clipboard" => {
            let arguments = Arguments::parse(words, &[], &[])?;
            let (name, rest) = machine_and(&arguments)?;
            match rest {
                [] => {
                    let text = host.clipboard(name)?;
                    if json {
                    } else if std::io::stdout().is_terminal() {
                        // What a guest put there can be anything: a terminal isn't given orders.
                        for line in text.lines() {
                            println!("{}", plain(line));
                        }
                    } else {
                        print!("{text}");
                        _ = std::io::stdout().flush();
                    }
                    Ok(json!({ "text": text }).into())
                }
                [text] => {
                    host.set_clipboard(name, text)?;
                    Ok(json!({ "text": text }).into())
                }
                _ => Err(invalid("Put one text on the clipboard. Quote it.")),
            }
        }
        _ => unreachable!("only the desktop's commands are passed here"),
    }
}
