# svm skill

An agent skill for [svm](https://github.com/swiftvm-app/cli): every project on a computer gets its Linux, macOS and Windows virtual machines from one shared base image per OS, instead of installing its own copy of each OS. Projects add only what they need on top, machines are deleted when the work is done, and the two macOS machines that macOS allows at once stay free for whoever needs them.

## Install

The skill comes with svm 0.8 or later, and needs `jq`:

```sh
brew install swiftvm-app/tap/svm jq
svm skill install             # for every project on this computer
svm skill install --project   # or into this repository, to commit with it
```

Both write the skill to `.agents/skills/svm` and link `.claude/skills/svm` to it: in your home folder, or in the repository. `--to <folder>` writes it to another agent's skills folder. After upgrading svm, run the same command again to bring the skill up to date: it replaces the skill's files, and nothing else.

## First use

The base images are built once per computer, when the first project needs them, or ahead of time:

```sh
svm-vms base linux     # about 10 minutes
svm-vms base windows   # about 30 minutes, downloads Windows 11 from Microsoft
svm-vms base macos     # 20 to 60 minutes, Apple silicon only, unattended on macOS 27 or later
```

## Use it in a project

Ask your agent:

> Set up svm for this project: develop on macOS, run tests on macOS, Linux and Windows.

It writes `scripts/vm` (or the path you ask for), `.svm/config` and `.svm/provision/` into the project, installs the project's tools into an image of its own on top of each base, and notes in AGENTS.md how to use it. Commit those files: anyone with this skill installed can then run `scripts/vm image` and work the same way.

`svm-vms status` shows the bases, who holds the Mac slots, every machine and image, and disk use.

## What's in here

| Path | What it is |
|---|---|
| `SKILL.md` | The rules and steps the agent follows |
| `scripts/svm-vms` | The helper the agent and `scripts/vm` run |
| `provision/` | How the base images are set up: change these and run `svm-vms base <os> --rebuild` |
| `templates/vm` | The `scripts/vm` that `svm-vms init` writes into a project |
