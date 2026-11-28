//! Builds the Linux guest agent for the host processor, and the Darwin agent on Apple silicon
//! Mac hosts. The binaries go into OUT_DIR for the host library to embed.
//!
//! The static Linux binary is linked with the linker that comes with Rust, so that no C toolchain for Linux is needed.
//! `CARGO_TARGET_<TARGET>_LINKER` names another one.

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
    if std::env::var("TARGET").as_deref() == Ok("aarch64-apple-darwin") {
        build_agent(
            &root,
            &target_directory,
            "aarch64-apple-darwin",
            &out.join("agent-macos"),
            built,
            false,
        );
    }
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
