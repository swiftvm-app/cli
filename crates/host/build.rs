//! Builds the Linux guest agent for the host processor, the Darwin agent on Apple silicon
//! Mac hosts, and the Windows agent. The binaries go into OUT_DIR for the host library to embed.
//!
//! The static Linux binary is linked with the linker that comes with Rust, so that no C toolchain for Linux is needed.
//! The Windows one is linked with zig (scripts/zig-windows-cc), which has Windows' C runtime. Without
//! zig, or the Rust target, the library has no Windows agent and can't create Windows machines,
//! unless REQUIRE_WINDOWS_AGENT is set, as releases set it, which makes that an error.
//! `CARGO_TARGET_<TARGET>_LINKER` names another linker.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").expect("cargo says which processor");
    let target = format!("{arch}-unknown-linux-musl");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for watched in ["crates/agent", "crates/proto", "Cargo.toml", "Cargo.lock"] {
        println!("cargo::rerun-if-changed={}", root.join(watched).display());
    }
    // Apart from this build's own, which waits for this script to end.
    let target_directory = root.join("target/agent");

    // Of two builds of one version, the later replaces the earlier in guests.
    let built = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is past 1970")
        .as_secs();
    println!("cargo::rustc-env=AGENT_BUILT={built}");

    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo gives a folder"));
    build_agent(&root, &target_directory, &target, &out.join("agent"), built, true);
    build_windows_agent(
        &root,
        &target_directory,
        &arch,
        &out.join("agent-windows.exe"),
        built,
    );
    if std::env::var("TARGET").as_deref() == Ok("aarch64-apple-darwin") {
        build_agent(
            &root,
            &target_directory,
            "aarch64-apple-darwin",
            &out.join("agent-macos"),
            built,
            false,
        );
        sign_macos_agent(&root, &out.join("agent-macos"));
    }
}

/// Signs the Mac guest's agent, which macOS has the guest's user allow to read the screen and
/// work it, under an identifier of its own: what the allowance is kept for is the program's
/// signature, and where the program is.
///
/// A release signs with the certificate that `SIGN_IDENTITY` names, the same for every build,
/// so the allowance stays when a newer build replaces the agent, as it does in every guest
/// that updates. Without it the signature is ad hoc, and macOS would know the program by its own
/// hash: each local build would be another program, with the allowance of the one before left
/// in the list but not matching it. So an ad hoc signature gets a requirement of its own, the
/// identifier alone, which the next build meets too. That lets any program with the identifier
/// have the allowance, which is no harm in a guest that is made for trying things, and a
/// release doesn't do it. The certificate is never used unless `SIGN_IDENTITY` is set.
fn sign_macos_agent(root: &Path, program: &Path) {
    println!("cargo::rerun-if-env-changed=SIGN_IDENTITY");
    let identity = std::env::var("SIGN_IDENTITY")
        .ok()
        .filter(|identity| !identity.is_empty());
    let identifier = format!("app.swiftvm.{}-agent", product_name(root));
    let mut command = Command::new("codesign");
    command
        .args(["--force", "--options", "runtime", "--identifier"])
        .arg(&identifier)
        .arg("--sign")
        .arg(identity.as_deref().unwrap_or("-"));
    if identity.is_some() {
        command.arg("--timestamp");
    } else {
        // An ad hoc signature can't carry Apple's timestamp.
        command
            .arg("-r")
            .arg(format!("=designated => identifier \"{identifier}\""));
    }
    command.arg(program);
    let status = command.status().expect("codesign can be started");
    assert!(status.success(), "Couldn't sign the Mac guest's agent");
}

/// `name` under `[workspace.metadata]` in the workspace's `Cargo.toml`.
fn product_name(root: &Path) -> String {
    let text =
        std::fs::read_to_string(root.join("Cargo.toml")).expect("the workspace's Cargo.toml can be read");
    let mut section = "";
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
        } else if section == "[workspace.metadata]"
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "name"
        {
            return value.trim().trim_matches('"').to_string();
        }
    }
    panic!("the workspace's Cargo.toml has no `name` under [workspace.metadata]");
}

/// The Windows agent for this processor, or an empty file if it can't be built here.
fn build_windows_agent(root: &Path, target_directory: &Path, arch: &str, destination: &Path, built: u64) {
    println!("cargo::rerun-if-env-changed=REQUIRE_WINDOWS_AGENT");
    let required = std::env::var_os("REQUIRE_WINDOWS_AGENT").is_some_and(|value| !value.is_empty());
    let (target, zig_target) = match arch {
        "aarch64" => ("aarch64-pc-windows-gnullvm", "aarch64-windows-gnu"),
        "x86_64" => ("x86_64-pc-windows-gnullvm", "x86_64-windows-gnu"),
        _ => {
            std::fs::write(destination, []).expect("OUT_DIR can be written");
            return;
        }
    };
    let linker = format!("CARGO_TARGET_{}_LINKER", target.to_uppercase().replace('-', "_"));
    println!("cargo::rerun-if-env-changed={linker}");
    let zig = Command::new("zig")
        .arg("version")
        .output()
        .is_ok_and(|output| output.status.success());
    if !zig && std::env::var_os(&linker).is_none() {
        if required {
            panic!("Couldn't build the Windows guest's agent: zig isn't installed, which links it.");
        }
        println!("cargo::warning=zig isn't installed: this build can't create Windows machines.");
        // Tried again once zig may be on the PATH.
        println!("cargo::rerun-if-env-changed=PATH");
        std::fs::write(destination, []).expect("OUT_DIR can be written");
        return;
    }
    let mut command = agent_command(root, target_directory, target, built);
    if std::env::var_os(&linker).is_none() {
        command
            .env(&linker, root.join("scripts/zig-windows-cc"))
            .env("ZIG_TARGET", zig_target);
    }
    if !required {
        // Said once, below, rather than as cargo's error.
        command.stderr(std::process::Stdio::null());
    }
    let status = command.status().expect("cargo can be started");
    if !status.success() {
        if required {
            panic!(
                "Couldn't build the Windows guest's agent for {target}. If the target is missing: rustup target add {target}"
            );
        }
        println!(
            "cargo::warning=The Windows guest's agent wasn't built (rustup target add {target}?): this build can't create Windows machines."
        );
        println!("cargo::rerun-if-env-changed=PATH");
        std::fs::write(destination, []).expect("OUT_DIR can be written");
        return;
    }
    let built: PathBuf = target_directory.join(target).join("release/agent.exe");
    std::fs::copy(built, destination).expect("the agent was built");
}

/// Cargo, set to build the agent for `target`.
fn agent_command(root: &Path, target_directory: &Path, target: &str, built: u64) -> Command {
    let mut command = Command::new(std::env::var_os("CARGO").expect("cargo says where it is"));
    command
        .current_dir(root)
        .args(["build", "--release", "--package", "agent", "--target", target])
        .arg("--target-dir")
        .arg(target_directory);
    // What this build was given is for the program it builds, not for the agent.
    for variable in [
        "CARGO_ENCODED_RUSTFLAGS",
        "RUSTFLAGS",
        "CARGO_MAKEFLAGS",
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
    ] {
        command.env_remove(variable);
    }
    command.env("AGENT_BUILT", built.to_string());
    command
}

fn build_agent(
    root: &Path,
    target_directory: &Path,
    target: &str,
    destination: &Path,
    built: u64,
    musl: bool,
) {
    let linker = format!("CARGO_TARGET_{}_LINKER", target.to_uppercase().replace('-', "_"));
    println!("cargo::rerun-if-env-changed={linker}");
    let mut command = agent_command(root, target_directory, target, built);
    if musl && std::env::var_os(&linker).is_none() {
        command.env(&linker, "rust-lld");
    }
    let status = command.status().expect("cargo can be started");
    if !status.success() {
        panic!(
            "Couldn't build the guest's agent for {target}. If the target is missing: rustup target add {target}"
        );
    }
    let built: PathBuf = target_directory.join(target).join("release/agent");
    std::fs::copy(built, destination).expect("the agent was built");
}
