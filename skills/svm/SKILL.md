---
name: svm
description: The required way for any project on this computer to make, use and remove svm virtual machines (Linux, macOS or Windows guests). Machines come from one shared base image per OS, with an optional per-project layer on top, and are deleted when the work is done so disk and the two macOS slots stay free. Use whenever a task needs a VM, a guest OS, svm, or testing, building or running something on Linux, macOS or Windows in a virtual machine, and when asked to set a project up to develop or test in VMs.
---

# svm: shared virtual machines

Every project on a computer shares svm's store. A Mac or Windows image is 15 to 30 GB, so a project that installs its own OS duplicates that. The rules below keep one copy of each OS on disk. Project images and machines take only what they add on top.

```
base-linux     base-macos     base-windows        one per OS, shared, built once
    │              │              │
proj-<project>-<hash>-<os>                         optional, per project, saved on top of the base
    │
<machine>                                          per task, deleted when done
```

`svm-vms` below is the helper `scripts/svm-vms` in this skill's folder. Run it by that path, or as `svm-vms` if it is on PATH (`command -v svm-vms`). Use it for everything that makes, starts, saves or deletes. Use plain `svm` for the work inside a machine: `exec`, `cp`, `ssh`, `share`, `forward`, `look`, `click`, `screenshot` and the rest.

## Before the first use

- svm 0.8 or later (`svm --version`), and `jq`. If either is missing, tell the user: `brew install swiftvm-app/tap/svm jq`. On Linux, svm's install script is `curl -fsSL https://github.com/swiftvm-app/cli/releases/latest/download/install.sh | sh`, and svm needs KVM.
- macOS guests need an Apple silicon Mac. The unattended macOS base needs macOS 27 or later on the host.
- This skill comes with svm: `svm skill install` puts it where agents find it for every project on the computer, and `svm skill install --project` into the current repository, to commit. Running it again after upgrading svm brings the skill to that version.
- `svm-vms status` shows which bases exist. A missing base is built once per computer with `svm-vms base <os>`: Linux takes about 10 minutes, Windows about 30 (it downloads about 9 GB from Microsoft), macOS 20 to 60 (it downloads about 25 GB from Apple). Ask the user before building one.

## A project that is set up

If the project has `.svm/config`, its `SCRIPT=` line names the project's VM script, `scripts/vm` unless it was put elsewhere. Use that script for the project's VM work, and read its `help`. It was written by `svm-vms init` (below), follows these rules, and knows the project's OSes and tools. `scripts/vm` below stands for it.

## Rules

1. Make machines only with `svm-vms new`. Never `svm create` from a catalog image (`ubuntu-24.04`, `debian-13`, `macos`, `windows`). Never use `--script`, `--ipsw` or `--iso`: each installs another copy of the OS, and `--script` also leaves a hidden `auto-*` image.
2. Save images only with `svm-vms save`, which saves on top of the base. Never `svm image save` without `--on-top`, and never `svm image import`: both write a full copy of the disk.
3. Delete every machine you made before you finish, even when the work failed: `svm-vms delete <machine>` or `svm-vms cleanup`. Don't keep stopped machines "for later". A project image is the way to keep a setup. The one exception is a kept machine (below), for state that builds up across tasks, such as a build cache.
4. macOS allows two running Macs on a computer, for all projects together. Start a Mac when you need it, and delete it as soon as you are done. Installing macOS takes a slot too. `svm-vms start` and `svm-vms base macos` wait for a free one. Never stop or delete another project's machine to get one.
5. Leave other projects' machines and images alone. `svm-vms delete` refuses them.
6. Don't change, rebuild or delete the bases unless the user asks. Building a missing base (`svm-vms base <os>`) is fine: other projects wait for a build that is already running. A macOS or Windows build can take an hour, so tell the user before you start one.

## Use a machine

```sh
m=$(svm-vms new linux e2e)        # or macos, windows. The second word names the task
svm-vms start "$m"                # returns once the guest answers; --desktop: once it is at its desktop
svm exec "$m" -- uname -a
svm share "$m" "$PWD" --read-only # the project, at /mnt/shared/<folder> in Linux
svm-vms delete "$m"
```

`new` prints the machine's name on stdout and nothing else there. It uses the project's image for the OS if there is one, else the base. `--fresh` uses the base anyway. Pass `svm create` options after `--`, such as `-- --memory 8G --cpus 6 --share ~/src`. A machine's disk can't be smaller than its image's: 32 GB for Linux, 64 GB for macOS and Windows. A new Mac's system volume has about 25 GB free. A larger `--disk` makes a Mac's disk file larger, but the guest's volume doesn't grow by itself: check with `svm exec <m> -- df -h /`.

The project is the git repository of the current folder (its main checkout, so worktrees share it), or the folder itself. `SVM_VMS_PROJECT=<folder>` names another. `svm-vms project` prints it and its image names.

Commands, in short:

| Command | Does |
|---|---|
| `new <os> [task] [--fresh] [-- <create options>]` | Makes a stopped machine of this project, prints its name |
| `new <os> <task> --keep` | A kept machine, named `<os>-<project>-<task>`. Asking again gives the same one |
| `start <machine> [--timeout <s>] [--gui] [--desktop]` | Starts it and waits for the guest, and with `--desktop` for its signed-in desktop. A Mac waits for a slot, 1800 s by default |
| `delete <machine>...` | Deletes at once, running or not. `rm` is the same |
| `cleanup [--images] [--all]` | Deletes this project's machines except kept ones. `--all` deletes kept ones too, `--images` its images |
| `save <machine>` | Saves a machine made from the base as this project's image, replacing the old one. Deletes the machine |
| `image-rm <os>` | Deletes this project's image for an OS |
| `status` | Bases, Mac slots and who holds them, all machines and images, disk use |
| `base <os> [--rebuild]` | Builds a missing base. One build per OS at a time |
| `gc [--hours <n>] [--yes]` | Lists, or deletes with `--yes`, machines of any project that are stopped and older than n hours (24) or whose project folder is gone. Only when the user asks |

## Set up a project

When the user asks to set a project up for VMs ("set up svm here: develop on macOS, test on Linux and Windows"):

1. Run `svm-vms init --dev <os> --test "<os> ..."` in the project. `--dev` is the OS that builds and tests run in; `--test` the OSes tests run on; `--script <path>` puts the project's VM script somewhere other than `scripts/vm`, when the user asks or the project has a place for such scripts. It writes:
   - `scripts/vm`: the project's command for its machines (`scripts/vm help`).
   - `.svm/config`: the OSes, and `OPTIONS_<os>` with `svm create` options per OS, such as `OPTIONS_macos='--cpus 6'`.
   - `.svm/provision/<os>.sh` (`windows.ps1`): empty scripts for the project's own tools. They run as the account in a machine of the base, in the repo folder, with sudo (an administrator on Windows), and the network.
2. Fill the provision scripts from what the project already says it needs: `rust-toolchain.toml`, `mise.toml`, `.tool-versions`, `package.json`, CI workflows, the README's build steps. Install only what the bases lack (see "The bases"). Don't build the project in them.
3. `scripts/vm image` builds the project's image for each OS. Fix a provision script and run it again until each builds.
4. Prove it: `scripts/vm run -- <the project's build and test command>` on the dev OS, and `scripts/vm test -- <a command>` across the test OSes.
5. Add to the project's AGENTS.md or CLAUDE.md, in its own style: builds and tests run with `scripts/vm run -- <cmd>`; tests on other OSes with `scripts/vm test [os...] -- <cmd>`; `scripts/vm down --all` when work pauses; no VMs made any other way.

Follow the project's rules for the files written, such as a ban on comments: the generated files have none.

What `scripts/vm` does:

| Command | Does |
|---|---|
| `up [os]` | Makes the project's kept machine for the OS if missing (`<os>-<project>-dev`, the repo shared read-write), starts it, waits for its desktop |
| `run [--os <os>] -- <cmd>` | Runs a command in the repo folder of that machine. On a Mac with 65536 open files |
| `test [os...] [--fresh] -- <cmd>` | For each OS in turn, starts its machine and runs `<cmd>` on the host with `VM` (the machine), `VM_OS` and `VM_REPO` (the repo folder in the guest) set, then stops it again unless it was running. `--fresh`: a new machine per run from the project's image, deleted after |
| `down [os\|--all]`, `shell [os]`, `destroy [os\|--all]`, `status` | Stop, open a shell, delete (and lose build caches), show |
| `image [os...]` | Rebuilds the project's images. Delete the OS's machine first with `destroy` |

A host command for `test` drives the guest with `svm exec "$VM" …` and the desktop commands (`svm look "$VM"`, `svm click "$VM" …`, `svm screenshot "$VM" …`).

## Keep a project's setup in its image

When a task installs the same things every time and that takes more than a minute or two, put them in the project's image once:

```sh
m=$(svm-vms new linux setup --fresh)
svm-vms start "$m"
svm exec "$m" -- sudo apt-get install -y postgresql   # whatever the project needs
svm-vms save "$m"                                     # -> proj-<project>-<hash>-linux
```

From then on, `svm-vms new linux` starts from it. The image holds only what the setup wrote, often a few hundred MB, because the base underneath is shared. To change it, run the same steps again with `--fresh`: `save` replaces the old image once no machine of this project stands on it. Keep one image per OS per project. Don't save images from machines that were themselves made from a project image: `save` refuses, because each such save adds a layer.

Put setup in the image, not in every machine's first start: a machine made from an image boots straight to a ready system.

## Keep a machine across tasks

When a project's work depends on state that builds up, such as Cargo's target folder where a cold build takes minutes, it may keep one machine per OS instead of making one per task:

```sh
m=$(svm-vms new macos dev --keep -- --cpus 6)   # the same machine every time: macos-<project>-dev
svm-vms start "$m" --desktop
# ... work ...
svm stop "$m"                                    # whenever the work pauses: a running Mac holds a slot
```

- Stop it as soon as the work pauses, not only when the task ends. A stopped machine costs only disk, and only what it wrote on top of its image.
- Keep the build cache on the guest's own disk, not in a shared folder.
- `cleanup` and `gc` leave kept machines alone. Delete one by name when it is no longer needed, or before saving the project image again, and make a new one from the new image.
- One kept machine per OS per project. Everything else stays per task.

## The bases

| Image | System | Account | What is in it |
|---|---|---|---|
| `base-linux` (about 2 GB) | Ubuntu 24.04, for the host's processor | The host's user name, sudo without a password | Xfce desktop (for `look`, `click`, `screenshot`), build-essential, git, curl, jq, Python 3 with pip and venv, Docker (starts on first use; the account is in `docker`) |
| `base-macos` (about 35 GB) | The newest macOS that Apple offers for the host | The host's user name, password `agent-vm` (`SVM_VMS_MAC_PASSWORD` when the base is built), sudo without a password, signs in by itself | Command Line Tools, Homebrew (`/opt/homebrew/bin`). The guest tools may read and work the screen (Accessibility) and control System Events, so `svm exec <m> -- osascript` with System Events works without a prompt. The background-activity notice is dismissed |
| `base-windows` (about 11 GB) | Windows 11 Pro for the host's processor, not activated | The host's user name, an administrator, signs in by itself | OpenSSH, Git for Windows |

All three have automatic updates, search indexing and sleep turned off. Their machines are thrown away, and background work slows starts and writes to each machine's own layer.

The scripts in `provision/` set the bases up. To change what a base holds, ask the user, edit its script, and run `svm-vms base <os> --rebuild`. That builds the new base beside the old one and takes its name. Project images keep standing on the old one, renamed `base-<os>-old-<date>`, until each project saves its image again. Then delete the old base.

## Commands in a Mac guest

Two things in svm 0.7's `svm exec` on a Mac, checked on `base-macos`:

- Open files are limited to 256 (the hard limit is unlimited). Parallel builds and tests run out. Raise it in the command: `svm exec <m> -- sh -c 'ulimit -n 65536 && <command>'`.
- The command runs in the System launchd domain, not in the signed-in account's session. The login keychain can't be reached, so `security add-generic-password`, and any program that keeps secrets in the keychain, fail with "Write permissions error". Run such a command in the account's session: `svm exec <m> -- sh -c 'sudo -n launchctl asuser $(id -u) sudo -n -u $(id -un) <command>'`.

## Fast starts

- Measured from `svm-vms start` on an Apple silicon Mac: Linux answers in 8 s and is at its desktop then; a Mac answers in 8 to 15 s and is at its desktop about 30 s after the start; Windows answers in 12 s and is at its desktop at 15 s. Use `--desktop` before `look`, `click` or `osascript`. A new machine takes only what it writes: a few MB for Linux and Windows, about 150 MB for a Mac.
- Every Windows machine's name starts with `windows-shared-`. Windows names the computer after the first 15 characters, and a machine whose computer name matches its image's skips a restart on its first start. `svm-vms new` does this; don't give Windows machines other names.
- To run the same test from a clean state several times in one task, `svm snapshot <m> clean` once and `svm revert <m> clean` between runs. That is faster than making a new machine.

## Disk

- `svm-vms status` shows what takes room. `du` counts each APFS clone in full, so Mac machines and images look several times larger than they are. A Mac machine's real cost is what it wrote.
- Install downloads (the macOS restore image, about 25 GB, and the Windows ISO, about 9 GB, in svm's cache: `~/Library/Caches/svm` on a Mac, `~/.cache/svm` on Linux) are read only while a base is built. After a build, delete them with the user's say-so. A rebuild downloads them again.

## When something fails

| Problem | Do |
|---|---|
| `there is no base-<os> yet` | Tell the user how long it takes (above), then `svm-vms base <os>` |
| `no Mac slot came free` | `svm-vms status` shows who holds the two slots. Tell the user. Don't stop their machines |
| `in-use` when saving or deleting an image | Machines still stand on it: `svm-vms cleanup`, then again |
| A machine won't answer | `svm info <m>`, `svm console <m>` for Linux. Then `svm-vms delete <m>` and make a new one |
| You find machines of this project left from earlier work | Delete them with `svm-vms cleanup` |
