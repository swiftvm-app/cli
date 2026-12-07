# The JSON API

Apps drive `svm` by running it with `--json` and reading what it prints. This page is version 1 of that API. `svm version --json` says which version a program speaks.

## Running a command

```sh
svm <command> [arguments] --json
```

| Channel | What it carries |
|---|---|
| Standard output | One JSON document on one line: the result, or an error. `watch` and `forward` are the exceptions below |
| Standard error | Progress, one JSON object per line, from the commands that report it. Nothing else, except from `console` and `ssh`, which connect a terminal |
| Exit status | 0: done. 1: failed. 2: the command line was wrong. `disk check` ends with 1 when a layer is damaged. `exec` ends as a shell would: the command's status (1 for a Windows status that is a non-zero multiple of 256), 128 plus the signal that ended it, 124 when it ran out of time, and 1 when it couldn't be run |

`--json` can go anywhere before `--`. What follows `--` belongs to the guest command.

### Errors

```json
{"error": {"code": "not-found", "message": "There is no machine called \"a\"."}}
```

`message` is for people. Programs act on `code`:

| Code | Meaning |
|---|---|
| `invalid-argument` | A name, size or option that can't be used. Exit status 2 |
| `not-found` | No machine, image or snapshot goes by that name |
| `already-exists` | The name is taken |
| `running` | The machine has to be stopped for this |
| `not-running` | The machine has to be running for this |
| `download` | An image or the engine couldn't be downloaded |
| `checksum` | A download isn't what its publisher says it should be |
| `image` | An image is damaged, or in a format that isn't read |
| `unsupported` | This computer, this build or this guest can't do it: `--nested` and `--script` for a Mac or a Windows guest, `--nested` on a computer that can't nest, an unattended Mac setup (`--password`) on a host older than macOS 27 |
| `engine` | The virtualization engine refused or failed |
| `protocol` | The other side of a connection said something that wasn't understood |
| `io` | A file or a socket failed |
| `guest` | The guest's agent doesn't answer, or nothing in the guest listens on the port |
| `timed-out` | It took longer than it was given |
| `in-use` | An image that machines or other images are built on |
| `limit` | A limit of this computer that frees up when something stops. A third Mac `start`ed while two run: try again once one has stopped. Exit status 1 |

Treat a code you don't know as a failure. Newer versions may add codes.

### Progress

`create`, `image save` and `image import` write a line on standard error when a step starts, then at most ten a second:

```json
{"progress": "downloading", "received": 104857600, "total": 471756800}
```

| `progress` | Fields | Step |
|---|---|---|
| `downloading` | `received`, `total` (bytes; `total` may be `null`) | The image is downloading. `create windows` reports the virtio-win drivers, OpenSSH and then Windows, the first time, each counting from 0 |
| `downloading-engine` | `received`, `total` | The engine and its firmware, the first time: cloud-hypervisor on Linux, and QEMU for Windows guests on either system |
| `installing` | `fraction` (0 to 1) | Apple’s restore installer is writing a macOS machine |
| `writing-disk` | `fraction` (0 to 1) | The image is being made into a layer, once per image |
| `compressing` | `fraction` | A machine's disk is being compressed into an image. Not for `image save --on-top`, which compresses nothing |
| `importing` | `fraction` | An exported image is being read |

`wait` writes a line whenever the guest's state changes:

```json
{"progress": "guest", "booted": true, "setup": {"state": "running", "name": "xfce", "step": "Installing packages"}}
```

`setup` is `null` in a guest without setup scripts. Its `state` is `pending`, `running`, `finished` or `failed`. `name` and `step` may be missing.

Ignore any `progress` value you don't know.

## Objects

Sizes are in bytes and times in seconds since 1970. A field marked optional may be missing.

### Machine

```json
{"name": "a", "state": "running", "pid": 4242, "id": "8599c623…", "image": "debian-13", "os": "linux", "arch": "arm64",
 "cpus": 2, "memory": 2147483648, "disk_size": 34359738368, "disk_used": 1060864,
 "disk_shared": 471756800, "user": "username", "created": 1795546459, "nested": false,
 "shares": [{"name": "Projects", "path": "/Users/username/Projects", "read_only": false}]}
```

| Field | Meaning |
|---|---|
| `state` | `running`, `stopped` or `broken` |
| `pid` | Optional. The machine's process, while it runs |
| `problem` | Optional. Why a `broken` machine can't be read. The fields below `problem` mean nothing for a broken machine |
| `id` | Made when the machine is created. A later machine with the same name has another |
| `os` | Guest operating system: `linux`, `macos` or `windows` |
| `disk_size` | The disk's size as the guest sees it |
| `disk_used` | Allocated bytes of the machine's writable disk or layer |
| `disk_shared` | What the layers under it take up. Other machines share them |
| `nested` | The guest can run virtual machines of its own |
| `shares` | The folders of this computer that it shares: [Share](#share) |

### Share

A folder of this computer that the guest reads and writes in place:

| Guest | Where it is |
|---|---|
| Linux | `/mnt/shared/<name>`, which the agent mounts |
| macOS 13 or later | `/Volumes/My Shared Files/<name>`, which macOS mounts by itself |
| Windows | `Z:\<name>`, a drive that the agent maps for every account. `svm` serves the folders over WebDAV on this computer's loopback address, which the guest reaches at `10.0.2.2`, under a path of the machine's own that only its agent is told |

```json
{"name": "Projects", "path": "/Users/username/Projects", "read_only": false}
```

| Field | Meaning |
|---|---|
| `name` | Its folder in the guest. Up to 36 letters, digits, `.`, `_` and `-`, not starting with `.` |
| `path` | The folder on this computer, as a full path |
| `read_only` | The guest can't change what is in it |
| `problem` | Optional. The folder isn't there, so the guest doesn't get it |

What either side writes, the other reads at once. A file deleted or renamed on this computer may still be found in the guest for a second, which is how long the guest keeps what it has looked up.

Files the guest writes there belong to this computer's user, whichever account in the guest writes them. A Linux machine created since shares existed gives its account this user's ID, so in the guest they belong to its account too.

Windows sees changes made on this computer when it next looks, which may take a few seconds, and doesn't follow links that point out of the folder. Files over 4 GB can't be copied through the drive.

### Image

| Field | Meaning |
|---|---|
| `id` | What `create` takes |
| `os` | Guest operating system: `linux`, `macos` or `windows` |
| `name` | The system, for a catalog image. What it was made from, for the others |
| `kind` | `catalog`, `saved` (made with `image save`) or `automatic` (made by the first machine with setup scripts) |
| `cached` | It is on this computer. For the `macos` catalog entry, the cache contains an Apple restore image. Creation checks Apple for the current compatible build |
| `size`, `user`, `created` | Optional. Only for images made from machines |
| `base` | Optional. The image that this one was saved on top of with `image save --on-top`: its layers are this image's, so that one can't be deleted while this one exists. Left out for an image that stands alone |
| `min_cpus`, `min_memory`, `min_disk` | Optional. The least that a machine of the image has: processors, memory in bytes, and disk size in bytes. `create` fails with `invalid-argument` for less, naming what is needed. One that isn't known yet is left out: all of them for `macos` until a restore image is in the cache, and `min_disk`. For a catalog Linux image that hasn't been downloaded, `min_disk` is its disk's size when this build was made, which the download may change |

An image that was saved from a machine needs a disk as large as the machine's, and the memory and processors of its system: a Linux image 1 processor and 256 MiB, a Windows image 1 processor and 2 GiB, a Mac image what Apple's restore image said. A Windows 11 image from Microsoft needs a disk of 32 GiB.

#### Images on top of others

`image save <machine> <name>` writes the machine's whole disk into one new compressed layer. Its time and its room are those of the disk, and it shares nothing with the image that the machine was made from. `image save <machine> <name> --on-top` saves only what the machine wrote since it was made. The image's layer is the machine's own layer, sealed as `snapshot` seals it, on the layers that the machine was built on, which are the image that it was made from and whatever snapshots lie between. Nothing is compressed again or copied, so the time and the `size` of the image are those of what the machine wrote, not of its disk. The machine goes on with a new layer on top.

- An image that others are built on can't be deleted: `in-use`, naming the images, and the machines too. So can't an image whose layers machines or images stand on. The source machine of an image saved on top stands on it until it is deleted, so `image save --delete` is how to replace an image by one on top of it.
- `rename` has the images that are built on one name it as their `base`.
- `image export` writes an image on top of others whole, as one layer, which takes as long as `image save` without `--on-top` and as much room as the disk holds. `image import` makes an image of its own, with no `base`.
- On a Mac there are no layers: an image is a copy of the disk made by APFS cloning, which also shares what the machine hasn't changed and takes room for what it writes. `--on-top` records `base` and holds the image to the same rule for deleting. A store on another file system copies the whole disk.
- Snapshots between an image and the machine that was saved on top of it are in the new image's layers.

How deep: at most 16 images can be saved on top of each other, and an image stands on 62 layers at most, itself and the layers under it, whichever comes first. A machine made from it has a layer of its own, and a snapshot of its own, which is the 64 that a disk takes. `image save --on-top` beyond either fails with `invalid-argument`, saying to save without `--on-top`, which makes an image of its own. A snapshot that would pass 63 layers fails the same way.

What reading through layers costs: nothing is read or searched below the layer that holds a cluster, beyond a lookup in the map of each layer in between. Every layer's map is read into memory when the disk is opened, 12 bytes for each 64 KiB of the disk: 12 MiB a layer for a disk of 64 GiB. Measured on this computer (Apple silicon, 64 GiB disk, 1 GiB of data in the lowest layer, a few clusters in each layer above it, read from the top, from the page cache; `cargo test --release -p disk --test depth -- --ignored`):

| Layers | Open | Memory | Sequential 1 MiB reads | Random 4 KiB reads |
|---|---|---|---|---|
| 1 | 1 ms | | 8135 MiB/s | 137167 a second (536 MiB/s) |
| 8 | 4 ms | | 8207 MiB/s | 131289 a second (513 MiB/s) |
| 16 | 7 ms | | 8247 MiB/s | 130255 a second (509 MiB/s) |
| 32 | 14 ms | | 7757 MiB/s | 118965 a second (465 MiB/s) |
| 63 | 52 ms | 372 MiB | 6295 MiB/s | 92838 a second (363 MiB/s) |

So a disk of 16 layers reads as fast as one of 1, within the noise, and one of 63 at 70 to 75 per cent. A guest's own disk is slower than any of these, and what a read costs there is that of the clusters it wasn't in the page cache for.

### Snapshot

`{"name": "one", "created": 1795546478, "size": 3555328}`. For Linux, `size` counts bytes allocated to the snapshot layer. For macOS, it counts bytes allocated to the disk and firmware copies, including blocks shared through APFS cloning.

### Guest

What the agent in a running guest reports:

```json
{"agent": "0.1.0", "host_name": "a", "system": "Debian GNU/Linux 13 (trixie)", "kernel": "6.12.118+deb13-arm64",
 "arch": "aarch64", "addresses": [{"interface": "enp0s1", "address": "192.168.64.65"}], "booted": true}
```

`system` and `setup` (as in `wait`'s progress) are optional.

## Commands

| Command | Result |
|---|---|
| `version` | `{"name": "svm", "version": "0.1.0", "api": 1}` |
| `images [--all]` | `{"images": [Image]}` |
| `create <image> ...` | `{"machine": Machine}`. Reports progress. `--share <folder>`, more than once, shares folders as `share` does |
| `list` | `{"machines": [Machine]}`, sorted by name |
| `create macos [--ipsw <file>]` | `{"machine": Machine}`. Installs from Apple or a local restore image on Apple silicon. Add `--password` for unattended account and guest tools setup on macOS 27 or later |
| `create windows [--iso <file> \| --language <name>] [--edition <name>]` | `{"machine": Machine}`. Without `--iso`, downloads Windows 11 from Microsoft, in `--language` (Microsoft's name for it, such as `French`, or a language tag, such as `fr`), or else in the first of the user's languages that Microsoft offers, or English. A refusal from Microsoft, a `--language` it doesn't offer that day, or a page without a checksum for the language, is `download`; the message names `--iso`. Reports progress while QEMU, the virtio-win drivers, OpenSSH and Windows download, the first time. The first `start` installs Windows unattended, and `wait` returns once it is done. Apple silicon Macs and Linux. `--share` shares folders as `share` does. `--script` and `--nested` fail with `invalid-argument` |
| `start <machine> [--gui]` | `{"machine": Machine}`. Returns once boot begins |
| `stop <machine> [--timeout <seconds>] [--force]` | `{"machine": Machine}`. Requests guest shutdown and cuts power if the timeout expires (30 seconds by default). `--force` cuts power immediately |
| `delete <machine>` | `{"deleted": "<machine>"}` |
| `share <machine> <folder> [--name <name>] [--read-only]` | `{"share": Share}`. Without a name, the share is named after the folder's last part. A running machine gets it at once: the answer comes once the guest has mounted it, or once that has been asked of a guest that is still starting. A machine started by an older build gets it at its next start, and the command fails with `protocol` |
| `unshare <machine> <name>` | `{"unshared": "<name>"}`. A running machine lets go of it at once, or, if an older build started it, at its next start, and the command fails with `protocol` |
| `info <machine>` | `{"machine": Machine, "guest": Guest or null, "guest_error": Error or null}`. `guest` is `null` for a machine that isn't running. `guest_error` is set when the agent didn't answer |
| `wait <machine>` | `{"guest": Guest}`. Reports progress |
| `exec <machine> -- <command>` | `{"exit": {"status": 0}, "output": "...", "errors": "..."}`. `exit` has `status`, or `signal`, and may have `"timed_out": true` or `error`. Output is collected, then printed: use `ssh` for a stream |
| `cp <from> <to>` | `{"copied": {"from": "...", "to": "..."}}` |
| `snapshot <machine> <name>` | `{"snapshot": Snapshot}`. `invalid-argument` while Windows is still being installed |
| `snapshots <machine>` | `{"snapshots": [Snapshot]}` |
| `revert <machine> <name>` | `{"machine": Machine, "reverted": "<name>"}` |
| `delete-snapshot <machine> <name>` | `{"machine": Machine, "deleted": "<name>"}` |
| `image save <machine> <name>` | `{"image": Image}`. Reports progress |
| `image rename <image> <name>` | `{"image": Image}` |
| `image delete <image>` | `{"deleted": "<image>"}` |
| `image export <image> <file>` | `{"exported": "<image>", "file": "<file>"}` |
| `image import <file>` | `{"image": Image}`. Reports progress |
| `vnc <machine>` | `{"socket": "<path>"}`. See [The screen](#the-screen) |
| `screenshot <machine> [<file>]` | `{"path": "<file>", "width": 1280, "height": 800}`. With `-` as the file, the PNG goes to standard output and nothing else is printed |
| `click`, `move`, `drag`, `scroll`, `type`, `key`, `open` | `{"clicked": [x, y]}`, `{"moved": [x, y]}`, `{"dragged": {"from": [x, y], "to": [x, y]}}`, `{"scrolled": "down"}`, `{"typed": <characters>}`, `{"pressed": ["ctrl+s"]}`, `{"opened": "<what>"}` |
| `clipboard <machine> [<text>]` | `{"text": "..."}` |
| `disk info <machine>` | `{"machine": "<machine>", "layers": [...]}`: each layer's `path`, `hash`, `sealed`, `capacity`, `file_bytes`, `used_by`, `contents` |
| `disk check <machine>` | `{"layers": [{"path": "...", "problems": [...]}]}` |

To restart `dev` through the JSON API, run `svm stop dev --json` and, after it succeeds, `svm start dev --json`. Use `svm wait dev --json` if the next command needs the guest to be ready.

`console`, `ssh` and `tunnel` stream guest data directly. `svm mcp` exchanges JSON-RPC messages over standard input and output. To restart `dev` through MCP, call `vm_power` with `{"machine":"dev","action":"restart"}`.

### Long-running commands

**`watch`** prints one line at once and another whenever a machine is created, deleted, started or stopped, or anything else in its Machine changes. Each line is a full `list`:

```json
{"machines": [Machine, ...]}
```

Replace your list with each line. Changes to `disk_used` and `disk_shared` alone don't produce a line, so those two can be out of date. `watch` looks once a second: a state that lasts less than a second may never show. It ends within a second of its standard output being closed, or when it is signalled. If the store can't be read, it ends with an error document, as other commands do, and exit status 1: start it again.

**`forward <machine> <port>[:<guest port>]...`** prints `{"forwarding": [{"local": 8080, "guest": 80}]}` once it listens on `127.0.0.1`, then runs until it is signalled. Port 0 asks for any free port, and `local` says which one it got. A connection that can't reach the guest writes `{"error": Error}` on standard error.

## The screen

`vnc` gives the path of a Unix socket that speaks RFB 3.8 with no password. Only the user who owns the machine can open it. A client connects to it as it would to any VNC server. The socket exists while the machine runs.

## Where data lives

| Variable | Default on macOS | Default on Linux | Holds |
|---|---|---|---|
| `SVM_HOME` | `~/Library/Application Support/svm` | `$XDG_DATA_HOME/svm` or `~/.local/share/svm` | Machines, images and layers |
| `SVM_CACHE` | `~/Library/Caches/svm` | `$XDG_CACHE_HOME/svm` or `~/.cache/svm` | Downloaded images and drivers, and the engines that `svm` downloads |
| `SVM_QEMU` | unset | unset | A `qemu-system-aarch64` or `qemu-system-x86_64` program for Windows guests, instead of the one that `svm` downloads. Its EDK2 firmware is next to it or in `../share/qemu` |
| `SVM_RUNTIME` | `/tmp/svm-<uid>` | `$XDG_RUNTIME_DIR/svm` or `/tmp/svm-<uid>` | Sockets whose path is too long for their machine's folder, and screenshots taken without a path |

Every program that uses the same folders sees the same machines. Several may run at once. A program with folders of its own sees none of another's machines, and shares no file with it.

A chosen `SVM_RUNTIME` is made, for this user alone, if it isn't there. Keep its path short: a socket's path has room for 103 bytes on macOS.

## Shipping the program in an app

- Give the program the app's own folders: set `SVM_HOME`, `SVM_CACHE` and `SVM_RUNTIME` for every command the app runs. Then it never meets an `svm` installed on the same computer, which keeps to the default folders. Set all three every time, rather than relying on them being unset: the app may be started from a shell where the user set them for their own `svm`.
- The program finds itself by its own path, never through `PATH`: machine processes and `ssh`'s proxy run the copy in the app.
- Each running machine is a process of the same program. Machine processes outlive the app. Replace the program by writing a new file and renaming it over the old one, never by writing into it: running machines keep the file they started from.
- On macOS the program needs the `com.apple.security.virtualization` entitlement. Re-signing it, for example with a Developer ID, has to keep that entitlement.
- On Linux, put `passt` next to the program, or rely on the system's. Its version must support `--vhost-user`. Shared folders need `virtiofsd` the same way: next to the program, or the system's.
- For Windows guests without a download on first use, put QEMU next to the program: `qemu-system-aarch64` with `edk2-aarch64-code.fd` and `edk2-arm-vars.fd` on Apple silicon, or `qemu-system-x86_64` with `edk2-x86_64-code.fd` and `edk2-i386-vars.fd`. On a Mac, sign QEMU with the `com.apple.security.hypervisor` entitlement. `scripts/build-qemu.sh` builds all of them.

## Changes to this API

Within version 1, a newer program may add fields to objects, codes to errors, values to `progress` and `state`, and new commands. It doesn't rename, remove or change the meaning of anything. A client should ignore what it doesn't know. Anything else is version 2.
