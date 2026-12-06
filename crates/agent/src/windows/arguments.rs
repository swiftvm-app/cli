//! A Windows guest's command line, which its programs read their arguments from.

use std::path::Path;

use proto::{Error, ErrorCode};

/// What cmd.exe reads in a command line, in quotes or not: it expands variables, escapes, runs
/// other commands and redirects. A quote would end the quotes that keep the rest plain.
const READ_BY_CMD: [char; 12] = ['"', '%', '!', '^', '&', '|', '<', '>', '(', ')', '\r', '\n'];

/// `argument` as the C runtime and CommandLineToArgvW read it back from a command line.
pub fn quote(argument: &str, line: &mut String) {
    if !argument.is_empty() && !argument.contains([' ', '\t', '\n', '\x0b', '"']) {
        line.push_str(argument);
        return;
    }
    line.push('"');
    let mut backslashes = 0;
    for character in argument.chars() {
        match character {
            '\\' => backslashes += 1,
            '"' => {
                // Each backslash before a quote is doubled, and the quote is escaped.
                line.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                line.push('"');
                backslashes = 0;
            }
            _ => {
                line.extend(std::iter::repeat_n('\\', backslashes));
                line.push(character);
                backslashes = 0;
            }
        }
    }
    // Before the closing quote, which they would otherwise escape.
    line.extend(std::iter::repeat_n('\\', backslashes * 2));
    line.push('"');
}

/// Whether `program` is a batch file, which Windows runs with cmd.exe /c: by its name as Windows
/// reads it, without the dots and spaces at its end.
pub fn is_batch(program: &Path) -> bool {
    let name = program.as_os_str().to_string_lossy();
    let name = name.trim_end_matches(['.', ' ']);
    let start = name.len().saturating_sub(4);
    name.get(start..)
        .is_some_and(|end| end.eq_ignore_ascii_case(".bat") || end.eq_ignore_ascii_case(".cmd"))
}

/// Refuses the arguments of the batch file `arguments[0]` that cmd.exe would read rather than
/// pass on, as Rust's own Command does: nothing reads a command's arguments but the command.
pub fn check_batch(arguments: &[String]) -> Result<(), Error> {
    let Some((program, arguments)) = arguments.split_first() else {
        return Ok(());
    };
    for argument in arguments {
        if let Some(character) = argument.chars().find(|character| READ_BY_CMD.contains(character)) {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "\"{program}\" is a batch file, whose arguments cmd.exe reads: they can't hold {character:?}. To have cmd.exe read them, run cmd.exe /c with the command."
                ),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_quoted_as_windows_reads_them() {
        let line = |arguments: &[&str]| {
            let mut line = String::new();
            for argument in arguments {
                if !line.is_empty() {
                    line.push(' ');
                }
                quote(argument, &mut line);
            }
            line
        };
        assert_eq!(line(&["cmd", "/c", "dir"]), "cmd /c dir");
        assert_eq!(line(&["a b", ""]), "\"a b\" \"\"");
        assert_eq!(line(&["say \"hi\""]), r#""say \"hi\"""#);
        assert_eq!(line(&[r"C:\a dir\"]), r#""C:\a dir\\""#);
        assert_eq!(line(&[r#"a\"b"#]), r#""a\\\"b""#);
        assert_eq!(line(&[r"C:\plain\path"]), r"C:\plain\path");
    }

    #[test]
    fn batch_files_are_known_by_their_names_as_windows_reads_them() {
        for program in [
            r"C:\x\build.bat",
            "make.CMD",
            "run.Bat. .",
            r"C:\Program Files (x86)\a.cmd",
        ] {
            assert!(is_batch(Path::new(program)), "{program}");
        }
        for program in ["cmd.exe", "bat", "x.bat.exe", "x.batch", "", "x.bat&calc"] {
            assert!(!is_batch(Path::new(program)), "{program}");
        }
    }

    #[test]
    fn what_cmd_would_read_is_refused_in_a_batch_files_arguments() {
        let check = |arguments: &[&str]| {
            check_batch(
                &arguments
                    .iter()
                    .map(|argument| argument.to_string())
                    .collect::<Vec<_>>(),
            )
        };
        assert!(check(&[]).is_ok());
        // The program's own path is the caller's, which may have parentheses.
        assert!(
            check(&[
                r"C:\Program Files (x86)\a.bat",
                "plain",
                "with space",
                r"C:\a\b",
                "-x=1"
            ])
            .is_ok()
        );
        for argument in [
            "a&calc",
            "a|b",
            "<in",
            ">out",
            "^",
            "(",
            ")",
            "%PATH%",
            "!x!",
            "say \"hi\"",
            "a\rb",
            "a\nb",
        ] {
            let error = check(&["a.bat", "fine", argument]).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgument, "{argument:?}");
        }
    }
}
