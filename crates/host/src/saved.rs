//! Images made from machines: those saved by name, and the automatic ones that the first machine
//! of a catalog image and its setup scripts leaves behind. Each is a note that names a sealed
//! layer.
//!
//! ```text
//! <store>/images/<name>.json    an image
//! ```
//!
//! Notes are added, renamed and removed with the store's lock held, which a sweep of unused
//! layers holds too.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::scripts::Script;
use crate::store::{GuestOs, Store, check_name};
use crate::{Context, Error, ErrorCode, Result, images, layers, mac_storage};

/// What a machine can be created from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageKind {
    /// Downloaded from its publisher.
    Catalog,
    /// Made from a machine, by name.
    Saved,
    /// Made from the first machine of a catalog image and its setup scripts.
    Automatic,
}

/// An image made from a machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedImage {
    pub name: String,
    pub kind: ImageKind,
    #[serde(default)]
    pub os: GuestOs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_requirements: Option<crate::mac_storage::MacRequirements>,
    /// The SHA-256 of a sealed Linux layer, empty for macOS image directories.
    pub layer: String,
    /// `arm64` or `x86-64`.
    pub arch: String,
    /// The account that the machine was created with, which machines made from it have.
    pub user: String,
    /// The size of the disk it was made of, in bytes: the least that a machine made from it gets.
    pub disk_size: u64,
    /// The image of the catalog that it goes back to.
    pub from: String,
    /// The image that it was saved on top of, whose layers it is built on. Left out for one that
    /// stands alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The setup scripts that an automatic image ran, by their names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<String>,
    /// What an automatic image is found by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Seconds since 1970.
    pub created: u64,
}

impl SavedImage {
    pub fn hash(&self) -> Result<[u8; 32]> {
        disk::layer::from_hex(&self.layer).ok_or_else(|| {
            Error::new(
                ErrorCode::Io,
                format!("The image \"{}\" names no layer it can be found by.", self.name),
            )
        })
    }

    /// What it holds, as the list of images shows it.
    pub fn description(&self) -> String {
        match self.kind {
            ImageKind::Automatic => format!("{} + {} ({})", self.from, self.scripts.join(", "), self.user),
            _ => format!("From {} ({})", self.from, self.user),
        }
    }
}

fn directory(store: &Store) -> PathBuf {
    store.root().join("images")
}

fn path(store: &Store, name: &str) -> PathBuf {
    directory(store).join(format!("{name}.json"))
}

/// What is wrong with `name` as the name of a new image.
pub(crate) fn check_new_name(store: &Store, name: &str) -> Result<()> {
    check_name(name).map_err(|_| {
        Error::new(
            ErrorCode::InvalidArgument,
            format!(
                "\"{name}\" can't be an image's name. Use 1 to 63 lowercase letters, digits and \"-\", \
                 with a letter or a digit first and last."
            ),
        )
    })?;
    if name == "macos" || images::find(name).is_ok() || name.starts_with(AUTOMATIC_PREFIX) {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            format!("\"{name}\" is the name of an image of the catalog, or kept for automatic ones."),
        ));
    }
    if path(store, name).exists() || mac_storage::image_dir(store, name).exists() {
        return Err(Error::new(
            ErrorCode::AlreadyExists,
            format!("An image called \"{name}\" exists already."),
        ));
    }
    Ok(())
}

/// The image called `name`, if there is one.
pub(crate) fn find(store: &Store, name: &str) -> Result<Option<SavedImage>> {
    if check_name(name).is_err() {
        return Ok(None);
    }
    let note = path(store, name);
    let bundle = mac_storage::image_dir(store, name);
    if bundle.try_exists().at("find", &bundle)? {
        if note.try_exists().at("find", &note)? {
            return Err(Error::new(
                ErrorCode::Image,
                format!(
                    "Both a Linux image and a macOS image are named \"{name}\". Rename the {name}.macos directory in the image store to an unused name ending in .macos."
                ),
            ));
        }
        return read_bundle(&bundle, name).map(Some);
    }
    read(&note)
}

fn read_bundle(bundle: &Path, name: &str) -> Result<SavedImage> {
    let mut image = read(&bundle.join(mac_storage::MANIFEST))?.ok_or_else(|| {
        Error::new(
            ErrorCode::Image,
            format!("The macOS image \"{name}\" has no manifest."),
        )
    })?;
    if image.os != GuestOs::Macos {
        return Err(Error::new(
            ErrorCode::Image,
            format!("The image \"{name}\" has the wrong operating system."),
        ));
    }
    // The directory's name is authoritative, including after an atomic rename.
    image.name = name.to_owned();
    Ok(image)
}

fn read(path: &Path) -> Result<Option<SavedImage>> {
    match std::fs::read(path) {
        Ok(text) => serde_json::from_slice(&text).map(Some).map_err(|error| {
            Error::new(
                ErrorCode::Io,
                format!("{} can't be used: {error}.", path.display()),
            )
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).at("read", path),
    }
}

/// Every image made from a machine, sorted by name. One whose note can't be read is left out.
pub(crate) fn all(store: &Store) -> Vec<SavedImage> {
    let mut found: Vec<SavedImage> = std::fs::read_dir(directory(store))
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter_map(|path| {
            let name = path.file_stem()?.to_str()?;
            check_name(name).ok()?;
            match path.extension()?.to_str()? {
                "json" => read(&path).ok().flatten(),
                "macos" => read_bundle(&path, name).ok(),
                _ => None,
            }
        })
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// Writes the image's note, whole or not at all. Called with the store's lock held.
pub(crate) fn write(store: &Store, image: &SavedImage) -> Result<()> {
    let folder = directory(store);
    std::fs::create_dir_all(&folder).at("create", &folder)?;
    let destination = path(store, &image.name);
    let partial = folder.join(format!(".{}.json.new", image.name));
    let mut text = serde_json::to_vec_pretty(image).expect("plain data");
    text.push(b'\n');
    // On the disk before it is renamed: a machine may be deleted once the image is noted.
    std::fs::File::create(&partial)
        .and_then(|mut file| {
            use std::io::Write;
            file.write_all(&text)?;
            file.sync_all()
        })
        .at("write", &partial)?;
    std::fs::rename(&partial, &destination).at("write", &destination)?;
    layers::sync_folder(&folder)
}

/// Where a Windows image keeps the firmware's variables that its machines start with: the boot
/// entry of the installed Windows is in them.
pub(crate) fn variables(store: &Store, name: &str) -> PathBuf {
    directory(store).join(format!("{name}.{VARIABLES}"))
}

/// The name of a machine's firmware variables, in its folder.
pub(crate) const VARIABLES: &str = "efi-vars.fd";

/// Puts a copy of the firmware variables at `source` beside the note of the Windows image
/// `name`, whole or not at all. Called with the store's lock held, before the note is written.
pub(crate) fn write_variables(store: &Store, name: &str, source: &Path) -> Result<()> {
    let folder = directory(store);
    std::fs::create_dir_all(&folder).at("create", &folder)?;
    let destination = variables(store, name);
    let partial = folder.join(format!(".{name}.{VARIABLES}.new"));
    std::fs::copy(source, &partial).at("copy", source)?;
    std::fs::File::open(&partial)
        .and_then(|file| file.sync_all())
        .at("write", &partial)?;
    std::fs::rename(&partial, &destination).at("write", &destination)?;
    layers::sync_folder(&folder)
}

/// Writes the note of a Windows image with the firmware's variables at `variables`, or of
/// another with none: the variables first, and not left when the note can't be written. Called
/// with the store's lock held.
pub(crate) fn publish(store: &Store, image: &SavedImage, variables: Option<&Path>) -> Result<()> {
    if let Some(source) = variables {
        write_variables(store, &image.name, source)?;
    }
    write(store, image).inspect_err(|_| {
        _ = std::fs::remove_file(self::variables(store, &image.name));
    })
}

/// Removes the image's note, and what is beside it. Called with the store's lock held.
pub(crate) fn remove(store: &Store, name: &str) -> Result<()> {
    let note = path(store, name);
    std::fs::remove_file(&note).at("delete", &note)?;
    match std::fs::remove_file(variables(store, name)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).at("delete", &variables(store, name));
        }
        _ => {}
    }
    layers::sync_folder(&directory(store))
}

/// Gives the image another name, and has the images built on it name it as their base. Called
/// with the store's lock held.
pub(crate) fn rename(store: &Store, image: &SavedImage, name: &str) -> Result<()> {
    if image.os == GuestOs::Macos {
        let source = mac_storage::image_dir(store, &image.name);
        std::fs::rename(&source, mac_storage::image_dir(store, name)).at("rename", &source)?;
        layers::sync_folder(&directory(store))?;
    } else {
        let renamed = SavedImage {
            name: name.to_string(),
            ..image.clone()
        };
        // The firmware's variables first: a note without them is an image that can't be used.
        if variables(store, &image.name).is_file() {
            write_variables(store, name, &variables(store, &image.name))?;
        }
        write(store, &renamed).inspect_err(|_| {
            _ = std::fs::remove_file(variables(store, name));
        })?;
        remove(store, &image.name)?;
    }
    for built in built_on(store, &image.name) {
        let moved = SavedImage {
            base: Some(name.to_string()),
            ..built
        };
        if moved.os == GuestOs::Macos {
            mac_storage::write_manifest(store, &moved)?;
        } else {
            write(store, &moved)?;
        }
    }
    Ok(())
}

/// The images that were saved on top of `name`.
pub(crate) fn built_on(store: &Store, name: &str) -> Vec<SavedImage> {
    all(store)
        .into_iter()
        .filter(|image| image.base.as_deref() == Some(name))
        .collect()
}

/// The names of the images that `image` is a base of: those saved on top of it, and those whose
/// layers stand on its layer. For deleting it.
pub(crate) fn dependents(store: &Store, image: &SavedImage) -> Vec<String> {
    let mut names: Vec<String> = built_on(store, &image.name)
        .into_iter()
        .map(|built| built.name)
        .collect();
    if let Ok(hash) = image.hash() {
        for other in all(store) {
            if other.name != image.name
                && other.os != GuestOs::Macos
                && let Ok(top) = other.hash()
                && top != hash
                && layers::stands_on(store, &top, &hash)
                && !names.contains(&other.name)
            {
                names.push(other.name);
            }
        }
    }
    names.sort();
    names
}

/// How many images are saved on top of each other, down from `image`, counting itself: 0 for one
/// that stands alone. `base` is the image it would be saved on top of.
pub(crate) fn levels(store: &Store, base: Option<&str>) -> usize {
    let mut levels = 0;
    let mut next = base.map(str::to_owned);
    // A note that was written by hand could name itself: this ends anyway.
    while let Some(name) = next.take() {
        if levels > MOST_LEVELS * 4 {
            break;
        }
        levels += 1;
        next = find(store, &name).ok().flatten().and_then(|found| found.base);
    }
    levels
}

/// How many images may be saved on top of each other.
pub(crate) const MOST_LEVELS: usize = 16;

/// What the names of automatic images start with.
pub(crate) const AUTOMATIC_PREFIX: &str = "auto-";

/// What the automatic image of the catalog image whose layer is `base`, set up by `scripts` for
/// the account `user`, is found by. A machine's password isn't part of it: each machine sets its
/// own when it first starts.
pub(crate) fn automatic_key(base: &[u8; 32], scripts: &[Script], user: &str) -> String {
    let mut context = graviola::hashing::sha2::Sha256Context::new();
    let mut add = |part: &[u8]| {
        // Each part with its length first, so that no two lists of parts read the same.
        context.update(&(part.len() as u64).to_le_bytes());
        context.update(part);
    };
    add(b"automatic image 1");
    add(base);
    add(images::ARCH.as_bytes());
    add(user.as_bytes());
    for script in scripts {
        add(&script.source);
    }
    disk::layer::to_hex(&context.finish())
}

/// The name of the automatic image that `key` finds.
pub(crate) fn automatic_name(key: &str) -> String {
    format!("{AUTOMATIC_PREFIX}{}", &key[..8])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(test: &str) -> Store {
        let root = std::env::temp_dir().join(format!("saved-test-{test}-{}", crate::random_hex(4).unwrap()));
        Store::new(root)
    }

    fn image(name: &str) -> SavedImage {
        SavedImage {
            name: name.into(),
            kind: ImageKind::Saved,
            os: GuestOs::Linux,
            mac_requirements: None,
            layer: "00".repeat(32),
            arch: images::ARCH.into(),
            user: "username".into(),
            disk_size: 1 << 30,
            from: "debian-13".into(),
            base: None,
            scripts: Vec::new(),
            key: None,
            created: 1,
        }
    }

    #[test]
    fn variables_are_not_left_without_their_note() {
        let store = store("variables");
        let source = directory(&store).join("source.fd");
        std::fs::create_dir_all(directory(&store)).unwrap();
        std::fs::write(&source, b"variables").unwrap();
        publish(&store, &image("win"), Some(&source)).unwrap();
        assert_eq!(std::fs::read(variables(&store, "win")).unwrap(), b"variables");
        // A note that can't be written takes the variables with it.
        std::fs::create_dir(path(&store, "bad")).unwrap();
        publish(&store, &image("bad"), Some(&source)).unwrap_err();
        assert!(!variables(&store, "bad").exists());
        // Renaming keeps them whole.
        rename(&store, &image("win"), "site").unwrap();
        assert_eq!(std::fs::read(variables(&store, "site")).unwrap(), b"variables");
        assert!(!variables(&store, "win").exists());
        std::fs::remove_dir_all(store.root()).unwrap();
    }

    #[test]
    fn notes_are_written_found_renamed_and_removed() {
        let store = store("notes");
        assert_eq!(find(&store, "dev").unwrap(), None);
        assert_eq!(
            check_new_name(&store, "macos").unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        write(&store, &image("dev")).unwrap();
        assert_eq!(find(&store, "dev").unwrap(), Some(image("dev")));
        assert_eq!(
            check_new_name(&store, "dev").unwrap_err().code,
            ErrorCode::AlreadyExists
        );
        assert_eq!(
            check_new_name(&store, "debian-13").unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            check_new_name(&store, "auto-1234").unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            check_new_name(&store, "../x").unwrap_err().code,
            ErrorCode::InvalidArgument
        );

        rename(&store, &image("dev"), "web").unwrap();
        assert_eq!(find(&store, "dev").unwrap(), None);
        assert_eq!(find(&store, "web").unwrap().unwrap().name, "web");
        write(&store, &image("app")).unwrap();
        let names: Vec<String> = all(&store).into_iter().map(|image| image.name).collect();
        assert_eq!(names, ["app", "web"]);
        remove(&store, "web").unwrap();
        assert_eq!(find(&store, "web").unwrap(), None);
        std::fs::remove_dir_all(store.root()).unwrap();
    }

    #[test]
    fn a_shared_name_keeps_both_images_and_the_linux_layer() {
        let store = store("collision");
        let linux = image("same");
        write(&store, &linux).unwrap();
        let layer = layers::path(&store, &linux.hash().unwrap());
        std::fs::create_dir_all(layer.parent().unwrap()).unwrap();
        std::fs::write(&layer, b"referenced").unwrap();
        let bundle = mac_storage::image_dir(&store, "same");
        std::fs::create_dir(&bundle).unwrap();
        let mac = SavedImage {
            os: GuestOs::Macos,
            layer: String::new(),
            ..linux.clone()
        };
        std::fs::write(
            bundle.join(mac_storage::MANIFEST),
            serde_json::to_vec(&mac).unwrap(),
        )
        .unwrap();

        let both = all(&store);
        assert_eq!(both.len(), 2);
        assert!(both.contains(&linux) && both.contains(&mac));
        assert_eq!(find(&store, "same").unwrap_err().code, ErrorCode::Image);
        layers::sweep(&store).unwrap();
        assert!(layer.exists());
        std::fs::rename(bundle, mac_storage::image_dir(&store, "desktop")).unwrap();
        mac_storage::remove_image(&store, "desktop").unwrap();
        layers::sweep(&store).unwrap();
        assert!(layer.exists());
        assert_eq!(find(&store, "same").unwrap(), Some(linux));
        std::fs::remove_dir_all(store.root()).unwrap();
    }

    #[test]
    fn an_automatic_image_is_found_by_its_base_scripts_and_account() {
        let docker = Script::find("docker").unwrap();
        let updates = Script::find("updates").unwrap();
        let base = [1; 32];
        let key = automatic_key(&base, std::slice::from_ref(&docker), "alice");
        assert_eq!(key, automatic_key(&base, std::slice::from_ref(&docker), "alice"));
        assert_ne!(
            key,
            automatic_key(&[2; 32], std::slice::from_ref(&docker), "alice")
        );
        assert_ne!(key, automatic_key(&base, std::slice::from_ref(&docker), "bob"));
        assert_ne!(
            key,
            automatic_key(&base, &[docker.clone(), updates.clone()], "alice")
        );
        assert_ne!(
            automatic_key(&base, &[docker.clone(), updates.clone()], "alice"),
            automatic_key(&base, &[updates, docker], "alice")
        );
        assert!(automatic_name(&key).starts_with("auto-") && automatic_name(&key).len() == 13);
    }
}
