# svm

Run Linux virtual machines on macOS and Linux, macOS virtual machines on Apple silicon Macs, and Windows 11 virtual machines on both. Each running machine has its own process.

![svm creating, starting and running commands in a Debian machine](docs/demo.gif)

It lives alongside the SwiftVM app and its `swiftvm` command: its own command, folders (`~/Library/Application Support/svm`, `~/Library/Caches/svm`, or `~/.local/share/svm` and `~/.cache/svm` on Linux) and variables (`SVM_HOME`, `SVM_CACHE`, `SVM_RUNTIME`). An app that ships `svm` inside it sets those three to folders of its own, so it never meets an installed `svm`: see [docs/api.md](docs/api.md#shipping-the-program-in-an-app).

## Install

```sh
curl -fsSL https://github.com/swiftvm-app/cli/releases/latest/download/install.sh | sh
```

It installs into `~/.local/bin`; `SVM_INSTALL_DIR` picks another folder and `SVM_VERSION` another release. Or with Homebrew:

```sh
brew install swiftvm-app/tap/svm
```

macOS 14 or later, or Linux with KVM (the user in the `kvm` group). The Mac programs are signed with a Developer ID and notarized.

## Install from source

```sh
scripts/install.sh            # into ~/.local/bin
scripts/install.sh ~/bin      # or into another folder
```

| System | Needs | Gets |
|---|---|---|
| macOS 14 or later | Rust, and the Linux musl target for this processor (`rustup target add aarch64-unknown-linux-musl`), which the guest agent is built for | The program, signed with the virtualization entitlement |
| Either | For Windows guests: [zig](https://ziglang.org) and the Windows target for this processor (`rustup target add aarch64-pc-windows-gnullvm`, or `x86_64-pc-windows-gnullvm`). Without them, the build warns and can't create Windows machines | The Windows guest agent, inside the program |
| Linux with KVM | Rust with the musl target for this processor, `musl-tools`, a C compiler and `curl`, and Docker for `virtiofsd`. The user must be in the `kvm` group | A static program, with `passt` and `virtiofsd` next to it. Without Docker, shared folders use the system's `virtiofsd` |

Installing again while machines run is safe: they keep the program they started with. To uninstall, delete the program (and `passt` and `virtiofsd` on Linux) from the folder.

## Use

```sh
svm create debian-13 --name dev --share ~/Projects
svm start dev
svm wait dev
svm ssh dev
svm help
```

To restart the `svm` machine named `dev`, run `svm stop dev && svm start dev`. From an MCP client connected to `svm mcp`, call `vm_power` with `{"machine":"dev","action":"restart"}`. The SwiftVM app uses `swiftvm restart <machine>` for its own machines.

Use `svm help create` or `svm image save --help` for command options and examples.
Terminal output uses color automatically. Set `NO_COLOR=1` for plain text.

Apps use `--json`, described in [docs/api.md](docs/api.md).

## Run a macOS guest

On an Apple silicon Mac, install from Apple’s latest compatible restore image and open Setup Assistant.

```sh
svm create macos --name dev-mac --user developer
svm start dev-mac --gui
```

To use an existing download, add `--ipsw /path/to/UniversalMac_Restore.ipsw` to `create`. Each new Mac defaults to 8 GiB of memory and a 64 GiB sparse disk.

In Setup Assistant, give the account the short name specified at creation. Open Terminal **inside the guest** and run `sudo sh /Volumes/SVMTOOLS/install.sh`. For `svm ssh`, also enable **Remote Login** in System Settings → General → Sharing.

With macOS 27 or later on both host and guest, adding `--password` to `create macos` provisions the account, enables Remote Login, installs the tools, has the account sign in by itself when the Mac starts (it is the account's password in `/etc/kcpassword`, which only root reads), and allows the tools to read and work the screen (see [below](#see-and-work-a-guests-desktop)), on first boot. Machines made from an image saved from it start at their desktop, ready to be looked at. A plain `start` runs the guest headlessly.

```sh
svm wait dev-mac
svm exec dev-mac -- sw_vers
svm cp README.md dev-mac:README.md
svm ssh dev-mac
svm stop dev-mac
```

Use `snapshot` and `revert` to restore the disk and firmware together. Use `image save` and `create` to copy an installed Mac in the same store. The copy inherits the guest’s accounts and files and receives a new virtual Mac identifier. Shared folders appear in `/Volumes/My Shared Files`, which macOS 13 and later mount by themselves. Programs run from a read-only share if they are signed, as on any Apple silicon Mac, and if the file has no `com.apple.quarantine` attribute: Gatekeeper kills a quarantined one, and nothing in the guest can lift that. Run `xattr -dr com.apple.quarantine <folder>` on this computer. macOS allows two macOS machines at once: a third `start` fails with the error code `limit`. Image archive transfer works for Linux and Mac guests. The desktop commands (`screenshot`, `look`, `click` and the others, [below](#see-and-work-a-guests-desktop)) work for a Mac that has been allowed to be read: see `svm allow`.

When copying an older saved Mac that lacks hardware requirements, pass its original restore image with `--ipsw`. The copy records the CPU and memory requirements for future saves.

## Run a Windows guest

On an Apple silicon Mac or on Linux with KVM, `svm` downloads Windows 11 from Microsoft for your processor and installs it:

```sh
svm create windows --name win
svm start win
svm wait win
```

The download is in the first of your languages that Microsoft offers Windows in, or English; `--language` picks another, by name or tag, such as `French` or `pt-BR`. Setup runs in the language of the disc, downloaded or given, which `svm` reads from its label. It is about 8.5 GB, checked against the checksum on Microsoft's download page, and kept in the cache, where later machines reuse it while Microsoft offers the same build. Nothing deletes it: remove old ones from `~/Library/Caches/svm/windows` (`~/.cache/svm/windows` on Linux) once no machine is still installing from them. `create windows` asks Microsoft each time, and Microsoft sometimes refuses, often over a VPN or after many requests: then download the ISO yourself, [Arm64](https://www.microsoft.com/software-download/windows11arm64) on a Mac or [x64](https://www.microsoft.com/software-download/windows11) on most Linux computers, and give it with `--iso`:

```sh
svm create windows --iso ~/Downloads/Win11_25H2_English_Arm64.iso --name win
```

The first start installs Windows unattended, which takes 10 to 30 minutes. `wait` returns once the guest agent answers. Windows machines run on QEMU, which `svm` downloads once, the first time it needs it: a build of its own, published with its releases, under 10 MB. `SVM_QEMU` names another `qemu-system-*` program, with its EDK2 firmware next to it or in `../share/qemu`.

`create windows` also downloads the virtio-win drivers (about 880 MB) and OpenSSH for Windows, once. It installs Windows 11 Pro without activating it; `--edition` picks another edition on the ISO, such as `"Windows 11 Home"`. Each machine defaults to 8 GiB of memory and a 64 GiB sparse disk. Without `--password`, the account gets a random password that nobody needs: `exec`, `cp` and `ssh` don't ask for one.

```sh
svm exec win -- cmd /c ver
svm cp README.md win:README.md
svm ssh win
svm stop win
```

Commands run as the machine's account, which is an administrator, signed in without its password: they have its profile, but no network credentials. Windows machines have no `--gui` and no VNC socket, but their screen is shown and worked by the desktop commands ([below](#see-and-work-a-guests-desktop)): a new machine signs its account in by itself, so that there is a desktop to look at. `snapshot`, `revert` and shared folders work: `svm share win ~/Projects` puts the folder at `Z:\Projects`, for every account. Setup scripts and nested virtualization don't, yet. `exec` and `cp` run as the machine's account: `--user` takes another real account of the guest, not `root` or `SYSTEM`. Programs on a shared folder run, also from a read-only one, which refuses every change.

`image save` works for Windows too, and `create <image>` makes a machine of it. A new machine starts with its own name and machine GUID, and restarts once to take the name: `wait` returns after that. It keeps the security identifier (SID) of the machine that was saved, so don't join such machines to a domain.

`image save --on-top` saves only what the machine wrote since it was made, on top of the image it was made from, for Linux, Windows and Mac machines alike. That takes the time and room of what was written, not of the whole disk. An image that others are built on can't be deleted. Up to 16 images can be saved on top of each other: [the API document](docs/api.md#images-on-top-of-others) has the limits and what reading through them costs.

## See and work a guest's desktop

The desktop commands work the same for macOS, Windows and Linux guests. A Linux guest needs a desktop, which a setup script gives it: `svm create ubuntu-24.04 --name dev --script xfce`.

`look` lists what is on the screen as numbered elements, read through the guest's own accessibility (AX on macOS, UI Automation on Windows, AT-SPI on Linux), and the other commands act on them by that number, by what they say, or by their accessibility id:

```sh
svm look dev
# dev · Linux · screen 1280x800 · look 1
# apps: mousepad*, xfce4-panel
# [21] window "Untitled 1 - Mousepad" 0,27 650x514
# [22] menu "File" 5,56 39x27
# [28] textfield focused 6,86 638x447

svm click dev File --then look --changes     # open a menu, and show only what changed
svm click dev 22                             # by number from the last look
svm click dev '#settings-save'               # by accessibility id, exact
svm focus dev 28 --then key Return           # give the keyboard to a part, then press a key
svm set dev 28 "hello"                       # replace what a text field holds
svm until dev --text "Saved" --timeout 10    # wait for the screen, not the machine
```

Places are in points, from the top left of the screen: pixels on Linux and Windows, and half of them on a Retina Mac. `screenshot --json` gives the `scale` that turns the pixels of the picture into points, and `look --image` saves a picture whose pixels are points. A number stays with its element from one look to the next and is never given to another. A text or an id that fits several elements fails, and lists their numbers. A number is read again before it is used, and fails if its element has gone: it never clicks somewhere else. Where accessibility says nothing, as at a login screen, `look --ocr` reads the pixels (Vision on a Mac, `tesseract` elsewhere).

`--then` strings steps together in one process, for the same machine: `svm click dev 12 --then type hello --then key Return --then look --changes`. A command ends with 0 when it is done, 1 when a step failed, 124 when `until` ran out of time, and 125 when the machine couldn't be asked.

A Mac only lets a program read its screen once someone at it allows that in System Settings. `svm create macos --password ...` does it when the machine is set up, and the grant stays in the saved image, so machines made from it need nothing. For another Mac: `svm allow dev --password <password>`. The grant is attached to the guest tools' code identity, `app.swiftvm.<name>-agent`, and an ad hoc build carries a requirement that names that identity, so the grant survives local rebuilds of `svm`. Only a build with another name, or a Developer ID (`SIGN_IDENTITY`) one that differs from the one that was allowed, needs `svm allow` again. Screen Recording is not part of it: macOS doesn't let a program ask for it, and the screen is read from the host.

A Windows machine's screen is read and worked from the host through QEMU's `screendump`, which a QEMU built without pixman lacks. `svm` downloads QEMU 11.1.4-2, which has it, and `scripts/build-qemu.sh` builds one the same way. A machine that is still running 11.1.4-1, or a `SVM_QEMU` without pixman, fails with a message that says so: stop and start the machine to take the new one, or point `SVM_QEMU` at a build with pixman. A new Windows machine signs its account in by itself (AutoLogon), which keeps the account's password in the guest, and in images saved from it, as the Mac does for its own sign-in. The tree is read by a small program that the agent compiles once, in the guest, and runs in the account's session.

## Agent skill

`svm` comes with a skill for coding agents ([skills/svm](skills/svm/README.md)). Agents that follow it make every project's machines from one shared base image per system, add only what a project needs on top, and delete machines when they are done, so that the disk holds one copy of each system and the two Mac slots stay free.

```sh
svm skill install             # for every project of this account
svm skill install --project   # into this repository, to commit with it
```

Both write the skill to `.agents/skills/svm` and link `.claude/skills/svm` to it, in the home folder or the repository; `--to <folder>` writes it to another folder. Installing again after an upgrade replaces the skill's files with the new version's. Then ask the agent to "set up svm for this project", naming the systems to develop and test on.

## Release

Run the Release workflow from the Actions tab, or:

```sh
gh workflow run release.yml -f version=patch    # or minor, major, or a version such as 1.2.0 or 1.2.0-beta.1
```

[.github/workflows/release.yml](.github/workflows/release.yml) sets the version in `Cargo.toml` ([scripts/set-version.sh](scripts/set-version.sh)), commits it to `main` and tags it. It then builds for macOS and Linux on arm64 and x86-64, signs and notarizes the Mac programs, publishes the release with `install.sh` and `SHA256SUMS`, and updates `Formula/svm.rb` in [swiftvm-app/homebrew-tap](https://github.com/swiftvm-app/homebrew-tap). A version with a hyphen is a pre-release, which leaves the latest release and the tap alone. A version that `Cargo.toml` already has is only tagged, as for the first release, 0.1.0.
