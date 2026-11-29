# svm

Run Linux virtual machines on macOS and Linux, and macOS virtual machines on Apple silicon Macs. Each running machine has its own process.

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

With macOS 27 or later on both host and guest, adding `--password` to `create macos` provisions the account, enables Remote Login, and installs the tools on first boot. A plain `start` runs the guest headlessly.

```sh
svm wait dev-mac
svm exec dev-mac -- sw_vers
svm cp README.md dev-mac:README.md
svm ssh dev-mac
svm stop dev-mac
```

Use `snapshot` and `revert` to restore the disk and firmware together. Use `image save` and `create` to copy an installed Mac in the same store. The copy inherits the guest’s accounts and files and receives a new virtual Mac identifier. Image archive transfer, shared-folder mounts and VNC desktop commands currently support Linux guests.

When copying an older saved Mac that lacks hardware requirements, pass its original restore image with `--ipsw`. The copy records the CPU and memory requirements for future saves.

## Release

Run the Release workflow from the Actions tab, or:

```sh
gh workflow run release.yml -f version=patch    # or minor, major, or a version such as 1.2.0 or 1.2.0-beta.1
```

[.github/workflows/release.yml](.github/workflows/release.yml) sets the version in `Cargo.toml` ([scripts/set-version.sh](scripts/set-version.sh)), commits it to `main` and tags it. It then builds for macOS and Linux on arm64 and x86-64, signs and notarizes the Mac programs, publishes the release with `install.sh` and `SHA256SUMS`, and updates `Formula/svm.rb` in [swiftvm-app/homebrew-tap](https://github.com/swiftvm-app/homebrew-tap). A version with a hyphen is a pre-release, which leaves the latest release and the tap alone. A version that `Cargo.toml` already has is only tagged, as for the first release, 0.1.0.
