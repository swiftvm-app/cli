//! The command index and the help page for each command.

use host::{NAME, Result};

use crate::invalid;
use crate::ui::{Tone, Ui};

/// Name, arguments, and description. The index and command pages share these entries.
type Entry = (&'static str, &'static str, &'static str);

const GROUPS: &[(&str, &[Entry])] = &[
    (
        "Machines",
        &[
            (
                "create",
                "<image> [options]",
                "Create a stopped machine from a catalog or saved image.",
            ),
            (
                "list",
                "",
                "List machines, their states and the resources they use. Also available as ls.",
            ),
            (
                "info",
                "<machine>",
                "Show the machine's configuration and details reported by its guest.",
            ),
            (
                "start",
                "<machine> [--gui]",
                "Start the machine and return once it begins to boot.",
            ),
            (
                "wait",
                "<machine> [options]",
                "Wait for the machine: the guest to boot, its agent to answer and its setup scripts to finish. To wait for something on its screen, use until.",
            ),
            (
                "stop",
                "<machine> [options]",
                "Shut down the guest. If it exceeds the timeout, cut the power.",
            ),
            (
                "delete",
                "<machine> [options]",
                "Delete the machine and its disk.",
            ),
            (
                "watch",
                "",
                "Report changes to machines until interrupted. With --json, emit the full list at startup and on each change.",
            ),
        ],
    ),
    (
        "Guest access",
        &[
            (
                "ssh",
                "<machine> [-- <ssh arguments>]",
                "Sign in with SSH through the guest agent.",
            ),
            (
                "exec",
                "<machine> [options] -- <command> [arguments]",
                "Run a guest command, pass piped input through and return its exit status.",
            ),
            (
                "console",
                "<machine>",
                "Connect to the serial console. Press Control-] to leave.",
            ),
            (
                "cp",
                "<from> <to> [options]",
                "Copy a file or directory between host and guest. Use <machine>:<path> for the guest side. Relative guest paths start in the account's home directory.",
            ),
            (
                "forward",
                "<machine> <port>[:<guest-port>]...",
                "Forward connections from localhost to guest ports until interrupted.",
            ),
            (
                "tunnel",
                "<machine> <port>",
                "Connect standard input and output to a guest port. SSH can use this as its ProxyCommand.",
            ),
        ],
    ),
    (
        "Shared folders",
        &[
            (
                "share",
                "<machine> <folder> [options]",
                "Share a host folder: /mnt/shared/<name> on Linux, /Volumes/My Shared Files/<name> on macOS, Z:\\<name> on Windows. A running guest gets the share immediately. Files it writes belong to the host user.",
            ),
            (
                "unshare",
                "<machine> <name>",
                "Stop sharing a folder with the guest.",
            ),
        ],
    ),
    (
        "Images & disks",
        &[
            (
                "images",
                "[--all]",
                "List catalog images and images saved from machines.",
            ),
            (
                "image",
                "<action>",
                "Save, rename, transfer and delete reusable machine images.",
            ),
            (
                "disk",
                "<action>",
                "Inspect the layers of a disk or check their integrity.",
            ),
        ],
    ),
    (
        "Snapshots",
        &[
            (
                "snapshot",
                "<machine> <name>",
                "Take a disk snapshot. A running machine shuts down for the snapshot and restarts afterward.",
            ),
            (
                "snapshots",
                "<machine>",
                "List the machine's snapshots and the space each one uses.",
            ),
            (
                "revert",
                "<machine> <name>",
                "Restore the disk to a snapshot. Later writes are lost. A running machine shuts down for the restore and restarts afterward.",
            ),
            ("delete-snapshot", "<machine> <name>", "Delete a disk snapshot."),
        ],
    ),
    (
        "Desktop",
        &[
            (
                "vnc",
                "<machine>",
                "Print the path to the guest's VNC socket. Only the host user can connect. No password is required.",
            ),
            (
                "screenshot",
                "<machine> [<file> | -]",
                "Save the full guest screen as a PNG, in the screen's pixels. By default, print its path in the runtime folder. Use - to write the PNG to standard output, which can't be done in a chain of steps. With --json, the result has width, height and scale: the pixels that make one point, 2 on a Retina Mac. Every place the commands take or print is in points, so divide a place in the picture by the scale, or take look --image, whose pixels are points.",
            ),
            (
                "look",
                "<machine> [options]",
                "List what is on the guest's screen as numbered elements: role, label, accessibility id and place, in points. A number stays with its element from one look to the next and is what the other commands take. Where a guest's accessibility says nothing, the pixels are read.",
            ),
            (
                "click",
                "<machine> <target> [options]",
                "Click an element, or a place in points from the top left of the screen.",
            ),
            (
                "move",
                "<machine> <target>",
                "Move the pointer to an element or a place.",
            ),
            (
                "drag",
                "<machine> <target> --to <target> [options]",
                "Drag the pointer from one element or place to another. The older form, drag <x> <y> <to-x> <to-y>, still works.",
            ),
            (
                "scroll",
                "<machine> [<target>] up|down|left|right [<notches>]",
                "Scroll the wheel over an element or a place. Defaults to three notches at the center of the screen.",
            ),
            (
                "focus",
                "<machine> <target>",
                "Give an element the keyboard, so that the key that follows goes to it. A part that can't be given the keyboard that way is clicked instead. On a Mac, space presses the part that has the keyboard, and Return presses the window's default button, so the first Return that follows the focus of a pop-up button, a menu button or a menu bar item (which takes the keyboard in name only) opens its menu instead, if none is open.",
            ),
            (
                "set",
                "<machine> <target> <text>",
                "Replace what a text field holds. The guest's accessibility puts the text in where the field takes a value; where it doesn't, the field is given the keyboard, all of it is selected with the guest's own chord (command-a on a Mac, control-a elsewhere) and the text is typed over it: for a text field only, and any other element (a button, a link) is refused. It reads the field again and fails if it holds something else, except a password's, which says nothing of what it holds. '' empties it.",
            ),
            (
                "until",
                "<machine> [options]",
                "Wait for something on the guest's screen: a text or an id to show or go. With no condition, wait for the screen to stop changing, 10 seconds at most. wait is the command that waits for the machine itself.",
            ),
            (
                "allow",
                "<machine> --password <password>",
                "Let the guest tools of a Mac read and work its screen: switch on Accessibility for them in System Settings, with the account's password. The grant stays in the machine's disk, and in images saved from it.",
            ),
            (
                "type",
                "<machine> <text>",
                "Type text at the current keyboard focus.",
            ),
            (
                "key",
                "<machine> <key>...",
                "Press keys in order. Examples include Return, Escape, Tab, F5, ctrl+s and ctrl+shift+t. On a Mac, a Return on its own, as the first key after a focus of a pop-up button, a menu button or a menu bar item, opens that menu instead, as macOS opens none for a Return; every other key, and any Return that something else came before, is pressed as it is.",
            ),
            (
                "open",
                "<machine> <target>",
                "Open an application, file or URL on the guest desktop.",
            ),
            (
                "clipboard",
                "<machine> [<text>]",
                "Read the guest clipboard or replace it with the given text.",
            ),
        ],
    ),
    (
        "Tools",
        &[
            (
                "mcp",
                "",
                "Serve the Model Context Protocol over standard input and output.",
            ),
            (
                "skill",
                "<action> [options]",
                "Install the agent skill that comes with this program. Agents that follow it make every project's machines from one shared base image per system, add only what a project needs on top, and delete machines when they are done, so that disk and the two Mac slots stay free.",
            ),
            (
                "version",
                "",
                "Print the installed version. With --json, include the API version.",
            ),
            (
                "help",
                "[command] [action]",
                "Show the command index or help for one command.",
            ),
        ],
    ),
];

fn actions(command: &str) -> &'static [Entry] {
    match command {
        "image" => &[
            (
                "save",
                "<machine> <name> [options]",
                "Save a machine as an image. New Linux machines receive a fresh hostname, machine ID and SSH keys. A new Mac receives a fresh machine identifier. A new Windows machine receives a computer name and machine GUID of its own. A running source machine shuts down and restarts unless deleted.",
            ),
            (
                "delete",
                "<image>",
                "Delete a saved image once no machines or images built on it remain. Also available as image rm.",
            ),
            ("rename", "<image> <name>", "Give a saved image a new name."),
            (
                "export",
                "<image> <file>",
                "Write a saved image to one file. An image saved with --on-top is written whole.",
            ),
            ("import", "<file> [options]", "Import an exported image."),
        ],
        "disk" => &[
            (
                "info",
                "<machine|layer>",
                "Show disk layers and what each holds. Accepts a machine name or a .layer file.",
            ),
            (
                "check",
                "<machine|layer>",
                "Check every layer of a stopped machine or a .layer file. Exit status 1 means the check found a problem.",
            ),
        ],
        "skill" => &[(
            "install",
            "[options]",
            "Write the skill where agents find it: for every project of this account, or with --project for the current repository, to commit with it. Installing again replaces the skill's files with this version's, and nothing else.",
        )],
        _ => &[],
    }
}

fn options(topic: &str) -> &'static [(&'static str, &'static str)] {
    match topic {
        "images" => &[("--all", "Include automatic images created by setup scripts.")],
        "create" => &[
            (
                "--ipsw <file>",
                "Install macOS from a local restore image, or supply the original IPSW for an older saved Mac. Fresh installations default to a compatible download from Apple.",
            ),
            (
                "--iso <file>",
                "Install Windows from this Windows 11 ISO, for this computer's processor, rather than download it from Microsoft.",
            ),
            (
                "--language <name>",
                "The language of the Windows downloaded from Microsoft, by name or tag: French, fr, pt-BR. Defaults to the first of your languages that Microsoft offers, or English.",
            ),
            (
                "--edition <name>",
                "The Windows edition on the ISO to install. Defaults to \"Windows 11 Pro\". Windows isn't activated.",
            ),
            ("--name <name>", "Machine name. Defaults to the image name."),
            (
                "--cpus <count>",
                "Virtual CPUs. Defaults to 4 or the host's available count, whichever is smaller.",
            ),
            (
                "--memory <size>",
                "Guest memory, such as 4G or 512M. Defaults to 4G for Linux and 8G for macOS and Windows.",
            ),
            (
                "--disk <size>",
                "Virtual disk capacity. Defaults to 32G for Linux and 64G for macOS and Windows.",
            ),
            ("--user <name>", "Guest account. Defaults to your host username."),
            (
                "--password <password>",
                "Set the guest account password. For a fresh Mac, enables unattended setup on macOS 27 or later, which ends with the account signing in by itself at startup and the guest tools allowed to read and work its screen (see allow), so that wait returns once that is done. Omit it to use Setup Assistant.",
            ),
            (
                "--script <script>",
                "Run a built-in script or a script file during first boot. Repeat to run several in order. Linux guests only: other guests fail with unsupported.",
            ),
            (
                "--share <folder>",
                "Mount a host folder in the guest. Repeat to share more folders.",
            ),
            (
                "--nested",
                "Enable nested virtualization on a Linux guest on Macs with M3 or later and macOS 15 or later. Fails with unsupported for other guests and computers.",
            ),
        ],
        "start" => &[(
            "--gui",
            "Open the native display of a macOS guest on this Mac. A Mac runs two virtual Macs at most: a third fails with limit, to try again once one has stopped.",
        )],
        "stop" => &[
            (
                "--timeout <seconds>",
                "Time to allow for shutdown. Default 30 seconds.",
            ),
            ("--force", "Cut the power immediately."),
        ],
        "wait" => &[("--timeout <seconds>", "Limit the wait. The default is unlimited.")],
        "delete" => &[("--force", "Allow deletion of a running machine.")],
        "share" => &[
            (
                "--name <name>",
                "Mount name in the guest. Defaults to the folder's name.",
            ),
            (
                "--read-only",
                "Allow the guest to read the folder without changing it.",
            ),
        ],
        "exec" => &[
            (
                "--user <name>",
                "Guest account to run as. Defaults to the machine's account.",
            ),
            (
                "--cwd <folder>",
                "Working directory. Defaults to the account's home folder.",
            ),
            (
                "--env <name=value>",
                "Set an environment variable. Repeat to set more.",
            ),
            (
                "--timeout <seconds>",
                "End the command after this interval with exit status 124.",
            ),
        ],
        "cp" => &[("--user <name>", "Guest account to use for the copy.")],
        "image save" => &[
            ("--delete", "Delete the source machine after saving the image."),
            (
                "--on-top",
                "Save only what the machine wrote since it was made, on the image it was made from. Takes time and room for that alone. The image can't be deleted while this one exists, and stands on 16 images and 62 layers at most.",
            ),
        ],
        "image import" => &[("--name <name>", "Override the name stored in the exported image.")],
        "skill install" => &[
            (
                "--project",
                "Install into the git repository of the current folder rather than the home folder: the skill goes in .agents/skills, and .claude/skills links to it.",
            ),
            (
                "--to <folder>",
                "Write the skill to this folder alone, for an agent that looks elsewhere.",
            ),
        ],
        "look" => &[
            (
                "--changes",
                "Show only what changed since the last look: + new, ~ different, - gone.",
            ),
            (
                "--app <name>",
                "Show the application whose name has this in it, in any case, rather than the one in front.",
            ),
            ("--all", "Show every application, rather than the one in front."),
            (
                "--region <x> <y> <w> <h>",
                "Show only what is in this part of the screen, in points.",
            ),
            (
                "--image[=<file>]",
                "Also save a picture whose pixels are points, so that its places match the list. Without a file, it goes where screenshots go.",
            ),
            (
                "--ocr",
                "Also read the text off the screen's pixels where accessibility doesn't tell it. A Mac reads with Vision, other computers with tesseract if it is installed.",
            ),
        ],
        "click" => &[
            ("--right", "Use the right mouse button."),
            ("--middle", "Use the middle mouse button."),
            ("--double", "Click twice."),
            ("--count <n>", "Click one, two or three times."),
        ],
        "drag" => &[
            ("--to <target>", "Where to drag to."),
            ("--right", "Drag with the right mouse button."),
            ("--middle", "Drag with the middle mouse button."),
        ],
        "until" => &[
            (
                "--text <text>",
                "Wait for the text to show, in any case, whole or in part.",
            ),
            ("--gone <text>", "Wait for the text to go."),
            (
                "--id <id>",
                "Wait for the accessibility id to show. Exact, in this case too.",
            ),
            ("--id-gone <id>", "Wait for the accessibility id to go."),
            (
                "--timeout <seconds>",
                "Give up after this long, with exit status 124. Default 30, or 10 with no condition, which isn't a failure.",
            ),
        ],
        "allow" => &[(
            "--password <password>",
            "The password of the account that is logged in at the guest's screen: the one the machine was created with.",
        )],
        _ => &[],
    }
}

fn invocation(ui: Ui, command: &str, args: &str) -> String {
    let command = ui.paint(Tone::Bold, format!("{NAME} {command}").trim_end());
    ui.command(&format!("{command} {args}"))
}

fn section(ui: Ui, title: &str, body: String) -> String {
    format!("{}\n{body}", ui.paint(Tone::Heading, title))
}

fn restart_example(ui: Ui) -> String {
    section(
        ui,
        "Restart a machine",
        ui.command(&format!("{NAME} stop dev && {NAME} start dev")),
    )
}

fn targets_section(ui: Ui) -> String {
    section(
        ui,
        "Targets",
        ui.pairs(&[
            ("12", "The element with this number in the last look. It is read again before use, and fails if it has gone or can't be told from others like it."),
            ("Save", "The element that says this, in any case: its label or its value. An exact match counts before a partial one, and what takes a click before what only says so. Several that remain fail, and their numbers are listed."),
            ("'#settings-save'", "The element whose accessibility id this is, exactly. Quote it: # starts a comment in a shell."),
            ("640 400", "A place, in points from the top left of the screen."),
        ]),
    )
}

fn chaining_section(ui: Ui) -> String {
    section(
        ui,
        "Chaining",
        ui.wrap(
            "--then <command> [arguments] follows with another step of look, click, move, drag, scroll, focus, set, until, type, key, open, clipboard or screenshot, for the same machine, in the same process, so that the numbers of one look are what they were for the next. Steps run in order until one fails. With --json, one document has the result of each step in steps, and the error and the step it came from if one failed. A -- ends the words of a step, --then included.",
            "  ",
            "  ",
        ),
    )
}

fn exit_section(ui: Ui) -> String {
    section(
        ui,
        "Exit status",
        ui.pairs(&[
            ("0", "Done."),
            ("1", "A step failed: nothing matched, or several did, or the guest said no."),
            ("2", "The command line was wrong. Nothing was done."),
            ("124", "A wait ran out of time."),
            ("125", "The machine couldn't be asked: it isn't running, its agent doesn't answer, or what it said wasn't understood."),
        ]),
    )
}

pub fn overview(ui: Ui) -> String {
    let groups: Vec<_> = GROUPS
        .iter()
        .map(|(label, commands)| {
            (
                *label,
                commands
                    .iter()
                    .map(|(name, _, _)| *name)
                    .collect::<Vec<_>>()
                    .join("  "),
            )
        })
        .collect();
    let examples = [
        ("create", "debian-13 --name dev"),
        ("start", "dev"),
        ("wait", "dev"),
        ("ssh", "dev"),
    ]
    .map(|(cmd, args)| invocation(ui, cmd, args))
    .join("\n");
    [
        format!(
            "{}\n{}",
            ui.version(),
            ui.wrap("Run Linux virtual machines on macOS and Linux.", "", "")
        ),
        section(
            ui,
            "Usage",
            [
                invocation(ui, "", "<command> [options]"),
                invocation(ui, "help", "<command> [action]"),
            ]
            .join("\n"),
        ),
        section(ui, "Commands", ui.pairs(&groups)),
        section(ui, "Quick start", examples),
        restart_example(ui),
        section(
            ui,
            "Options",
            ui.pairs(&[
                (
                    "-h, --help",
                    "Show the index. Place directly after a command or action for its help.",
                ),
                (
                    "--version",
                    "Use in place of a command to print the installed version.",
                ),
                (
                    "--json",
                    "Write JSON results to stdout and progress events to stderr.",
                ),
            ]),
        ),
    ]
    .join("\n\n")
}

/// Look for a help flag on our side of `--`, skipping values such as `--password --help`.
pub fn requested(words: &[String], json: bool) -> Option<&[String]> {
    let own = &words[..words.iter().position(|w| w == "--").unwrap_or(words.len())];
    let (command, rest) = own.split_first()?;
    if matches!(command.as_str(), "help" | "-h" | "--help") {
        if let Some((last, topic)) = rest.split_last()
            && matches!(last.as_str(), "--help" | "-h")
        {
            return Some(topic);
        }
        return Some(rest);
    }
    // JSON commands keep their documented result or argument error on stdout.
    if json {
        return None;
    }
    let nested = !actions(command).is_empty() && rest.first().is_some_and(|w| !w.starts_with('-'));
    let (topic, args) = own.split_at(if nested { 2 } else { 1 });
    // A lone -h requests help. It is also valid positional text, e.g. `type dev -h`.
    if args == ["-h"] {
        return Some(topic);
    }
    if args.iter().any(|arg| arg == "--help") {
        let options = options(&topic.join(" "));
        let mut words = args.iter();
        while let Some(word) = words.next() {
            if word == "--help" {
                return Some(topic);
            }
            if options
                .iter()
                .any(|(usage, _)| usage.split_once(' ').is_some_and(|(flag, _)| flag == word))
            {
                words.next();
            }
        }
    }
    None
}

pub fn page(ui: Ui, topic: &[String]) -> Result<String> {
    if topic.is_empty() {
        return Ok(overview(ui));
    }
    let entry = match topic {
        [name] => {
            let name = match name.as_str() {
                "ls" => "list",
                "--version" => "version",
                other => other,
            };
            GROUPS
                .iter()
                .flat_map(|(_, entries)| *entries)
                .find(|(key, _, _)| *key == name)
        }
        [parent, name] => {
            let name = if parent == "image" && name == "rm" {
                "delete"
            } else {
                name
            };
            actions(parent).iter().find(|(key, _, _)| *key == name)
        }
        _ => None,
    };
    let Some(&(name, args, about)) = entry else {
        return Err(invalid(format!(
            "Unknown help topic \"{}\". Run `{NAME} help` to list commands.",
            topic.join(" ")
        )));
    };
    let name = if topic.len() == 2 {
        format!("{} {name}", topic[0])
    } else {
        name.to_string()
    };
    let mut sections = vec![
        section(ui, "Usage", invocation(ui, &name, args)),
        ui.wrap(about, "", ""),
    ];
    let children = actions(&name);
    if !children.is_empty() {
        let rows: Vec<_> = children
            .iter()
            .map(|(action, _, about)| (*action, *about))
            .collect();
        sections.push(section(ui, "Actions", ui.pairs(&rows)));
        sections.push(section(
            ui,
            "Example",
            invocation(ui, "help", &format!("{name} {}", children[0].0)),
        ));
    }
    let options = options(&name);
    if !options.is_empty() {
        sections.push(section(ui, "Options", ui.pairs(options)));
    }
    match name.as_str() {
        "create" => {
            sections.push(section(
                ui,
                "Built-in scripts",
                ui.wrap(&host::setup_scripts().join(", "), "  ", "  "),
            ));
            sections.push(ui.wrap(
                "Catalog machines reuse an automatic image when the setup scripts and account match.",
                "",
                "",
            ));
            sections.push(section(
                ui,
                "Example",
                invocation(ui, "create", "debian-13 --name dev --memory 2G"),
            ));
            sections.push(section(
                ui,
                "Windows",
                invocation(ui, "create", "windows --name win --language French"),
            ));
        }
        "start" | "stop" => sections.push(restart_example(ui)),
        "look" => {
            sections.push(section(
                ui,
                "Lines",
                ui.wrap(
                    "[12] button \"Save\" #settings-save 640,400 80x24: the number, the role, the label, the accessibility id after #, and the left, top, width and height in points. With --json, each element has number, role, label, id, x, y, width, height, and value, states, application and depth where there are some. The roles read the same on every system: button, textfield, text, checkbox, menuitem, tab, link and the like, and ocr for what was read off the pixels.",
                    "",
                    "",
                ),
            ));
            sections.push(targets_section(ui));
            sections.push(chaining_section(ui));
            sections.push(exit_section(ui));
            sections.push(section(
                ui,
                "Example",
                [
                    invocation(ui, "look", "dev --app TextEdit"),
                    invocation(
                        ui,
                        "click",
                        "dev 12 --then type hello --then key Return --then look --changes",
                    ),
                ]
                .join("\n"),
            ));
        }
        "click" | "move" | "drag" | "scroll" | "focus" | "set" => {
            sections.push(targets_section(ui));
            sections.push(chaining_section(ui));
            sections.push(exit_section(ui));
        }
        "type" | "key" | "open" | "clipboard" | "screenshot" => {
            sections.push(chaining_section(ui));
            sections.push(exit_section(ui));
        }
        "until" => {
            sections.push(ui.wrap(
                "Text is looked for in the guest's accessibility and in the screen's pixels, and only when the screen is still: asking a desktop for its parts while it changes can bring it down. An id is looked for in accessibility only.",
                "",
                "",
            ));
            sections.push(chaining_section(ui));
            sections.push(exit_section(ui));
            sections.push(section(
                ui,
                "Example",
                [
                    invocation(
                        ui,
                        "click",
                        "dev '#settings-save' --then until --id-gone settings-save",
                    ),
                    invocation(ui, "until", "dev --text \"Saved\" --timeout 10"),
                ]
                .join("\n"),
            ));
        }
        "allow" => {
            sections.push(ui.wrap(
                "macOS lets a program read what is on a screen as a tree of its parts, and work it, only when someone at that screen allows it in System Settings and gives the account's password. This does what that someone would: it opens the list of what may do so, turns the switch on for the guest tools, and types the password where macOS asks for it, using the machine's screen and keyboard. It checks with the guest tools that it took. Screen Recording is not asked for: macOS doesn't let a program ask for it, and the screen is read from the host. Only a Mac asks. Creating a Mac with --password does this when its setup is done, so a machine made from an image saved from it needs nothing.",
                "",
                "",
            ));
            sections.push(section(
                ui,
                "Example",
                invocation(ui, "allow", "dev --password secret"),
            ));
        }
        "skill" | "skill install" => {
            sections.push(section(
                ui,
                "What the skill does",
                [
                    "Agents that follow it make machines only through its helper, scripts/svm-vms, and keep to these rules:",
                    "- One base image per system for the whole account: base-linux (Ubuntu with an Xfce desktop, Docker and build tools), base-macos (Command Line Tools and Homebrew, signed in by itself, its screen open to the desktop commands) and base-windows (Git, signed in by itself). Each is built the first time a project needs it, after the agent asks: macOS and Windows take up to an hour and download their installers.",
                    "- A project may save one image per system on top of a base, which holds only what the project added, and keep one machine per system for its build caches, stopped when idle.",
                    "- Other machines are made for a task and deleted when it is done. A Mac waits for one of the two slots that macOS allows, and an agent never stops or deletes another project's machine.",
                    "- No other installation of a system: no create from the catalog, no --script, --ipsw or --iso, and no image saved whole.",
                    "- Asked to set a project up, the agent writes a VM script (scripts/vm, or another path), .svm/config and .svm/provision into it, to commit.",
                    "Read SKILL.md in the installed folder for the whole of it.",
                ]
                .iter()
                .map(|line| {
                    let after = if line.starts_with("- ") { "    " } else { "  " };
                    ui.wrap(line, "  ", after)
                })
                .collect::<Vec<_>>()
                .join("\n"),
            ));
            sections.push(section(
                ui,
                "Example",
                [
                    invocation(ui, "skill install", ""),
                    invocation(ui, "skill install", "--project"),
                ]
                .join("\n"),
            ));
        }
        "exec" => sections.push(section(ui, "Example", invocation(ui, "exec", "dev -- uname -a"))),
        "mcp" => {
            sections.push(section(
                ui,
                "Claude Code",
                ui.command(&format!("claude mcp add {NAME} -- {NAME} mcp")),
            ));
            sections.push(section(
                ui,
                "Client configuration",
                ui.wrap(
                    &format!(r#"{{"mcpServers": {{"{NAME}": {{"command": "{NAME}", "args": ["mcp"]}}}}}}"#),
                    "  ",
                    "    ",
                ),
            ));
            sections.push(ui.wrap(
                r#"Start with vm_list. To restart dev, call vm_power with {"machine":"dev","action":"restart"}. Desktop tools need a machine created with a desktop script such as --script xfce."#,
                "",
                "",
            ));
        }
        _ => {}
    }
    Ok(sections.join("\n\n"))
}
