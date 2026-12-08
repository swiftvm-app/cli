//! A virtual Mac's boot disk and firmware storage must be copied at the same point in time.
//! Snapshots and images each keep them in a directory. The machine is held stopped while they
//! are copied. On APFS, std::fs::copy clones their blocks.

use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::host::SnapshotInfo;
use crate::saved::{self, SavedImage};
use crate::store::{Store, check_name};
use crate::{Context, Error, ErrorCode, Result, engine, layers};

pub(crate) const DISK: &str = "disk.raw";
pub(crate) const AUX: &str = "AuxiliaryStorage";
pub(crate) const MODEL: &str = "hardware-model.bin";
const RESTORE: &str = ".restore-macos";
pub(super) const MANIFEST: &str = "image.json";

/// The resource floors Apple reports for a restore image and its selected hardware model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MacRequirements {
    pub cpus: u32,
    pub memory: u64,
}

impl MacRequirements {
    const FILE: &str = "restore-requirements.json";

    pub fn read(directory: &Path) -> Result<Option<Self>> {
        let path = directory.join(Self::FILE);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|error| {
                Error::new(
                    ErrorCode::Io,
                    format!("Could not read {}: {error}", path.display()),
                )
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).at("read", &path),
        }
    }

    pub fn write(self, directory: &Path) -> Result<()> {
        let path = directory.join(Self::FILE);
        fs::write(&path, serde_json::to_vec(&self).expect("plain data")).at("write", &path)
    }

    /// The restore installer's own check, after the download. Only the Mac engine has one.
    #[cfg(target_os = "macos")]
    pub fn check(self, cpus: u32, memory: u64) -> Result<()> {
        if cpus < self.cpus || memory < self.memory {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "This macOS image requires at least {} CPUs and {} MiB of memory.",
                    self.cpus,
                    self.memory.div_ceil(1 << 20)
                ),
            ));
        }
        Ok(())
    }
}

pub(super) fn image_dir(store: &Store, name: &str) -> PathBuf {
    store.root().join("images").join(format!("{name}.macos"))
}

pub(super) fn image_disk(store: &Store, image: &SavedImage) -> PathBuf {
    image_dir(store, &image.name).join(DISK)
}

fn copy_file(source: &Path, target: &Path, name: &str) -> Result<()> {
    let path = source.join(name);
    let output = target.join(name);
    fs::copy(&path, &output).at("copy", &path)?;
    fs::File::open(&output)
        .and_then(|file| file.sync_all())
        .at("write", &output)
}

/// Publishes every file in one rename. The caller holds the lock that owns the destination
/// directory (store lock for saved images, machine lock for restores).
fn publish(parent: &Path, destination: &Path, fill: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    fs::create_dir_all(parent).at("create", parent)?;
    let partial = parent.join(".writing-macos");
    discard(&partial)?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&partial)
        .at("create", &partial)?;
    let result = (|| {
        fill(&partial)?;
        layers::sync_folder(&partial)?;
        fs::rename(&partial, destination).at("write", destination)?;
        layers::sync_folder(parent)
    })();
    if result.is_err() {
        _ = discard(&partial);
    }
    result
}

fn discard(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result.at("remove", path),
    }
}

fn snapshot_info(path: &Path, name: &str) -> Result<(SystemTime, SnapshotInfo)> {
    let modified = fs::metadata(path)
        .and_then(|entry| entry.modified())
        .at("read", path)?;
    let mut size = 0;
    for file in [DISK, AUX] {
        let file = path.join(file);
        size += fs::metadata(&file).at("read", &file)?.blocks() * 512;
    }
    Ok((
        modified,
        SnapshotInfo {
            name: name.into(),
            created: modified.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            size,
        },
    ))
}

pub(super) fn snapshots(directory: &Path) -> Result<Vec<SnapshotInfo>> {
    let parent = directory.join("snapshots");
    let entries = match fs::read_dir(&parent) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result.at("list", &parent)?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.at("list", &parent)?;
        let name = entry.file_name();
        if let Some(name) = name.to_str().filter(|name| check_name(name).is_ok()) {
            found.push(snapshot_info(&entry.path(), name)?);
        }
    }
    found.sort_by_key(|(modified, _)| *modified);
    Ok(found.into_iter().map(|(_, info)| info).collect())
}

pub(super) fn snapshot(directory: &Path, name: &str) -> Result<SnapshotInfo> {
    check_name(name)?;
    let parent = directory.join("snapshots");
    let destination = parent.join(name);
    if destination.try_exists().at("find", &destination)? {
        return Err(Error::new(
            ErrorCode::AlreadyExists,
            format!("The snapshot \"{name}\" exists already."),
        ));
    }
    publish(&parent, &destination, |partial| {
        copy_file(directory, partial, DISK)?;
        copy_file(directory, partial, AUX)
    })?;
    snapshot_info(&destination, name).map(|(_, info)| info)
}

pub(super) fn find_snapshot(directory: &Path, name: &str) -> Result<PathBuf> {
    check_name(name)?;
    let source = directory.join("snapshots").join(name);
    if !source.is_dir() {
        return Err(Error::new(
            ErrorCode::NotFound,
            format!("There is no snapshot called \"{name}\"."),
        ));
    }
    Ok(source)
}

pub(super) fn delete_snapshot(directory: &Path, name: &str) -> Result<()> {
    let source = find_snapshot(directory, name)?;
    let trash = directory.join("snapshots/.deleted");
    discard(&trash)?;
    fs::rename(&source, &trash).at("remove", &source)?;
    discard(&trash)
}

pub(super) fn revert(directory: &Path, name: &str) -> Result<()> {
    let source = find_snapshot(directory, name)?;
    publish(directory, &directory.join(RESTORE), |partial| {
        copy_file(&source, partial, DISK)?;
        copy_file(&source, partial, AUX)
    })?;
    recover(directory)
}

/// Finishes a restore interrupted between replacing the disk and the firmware, before either
/// is used again. The marker directory appears only once both staged files are durable.
pub(crate) fn recover(directory: &Path) -> Result<()> {
    let staged = directory.join(RESTORE);
    if !staged.try_exists().at("find", &staged)? {
        return Ok(());
    }
    for file in [DISK, AUX] {
        let source = staged.join(file);
        if source.try_exists().at("find", &source)? {
            fs::rename(&source, directory.join(file)).at("restore", &source)?;
        }
    }
    layers::sync_folder(directory)?;
    fs::remove_dir(&staged).at("remove", &staged)?;
    layers::sync_folder(directory)
}

/// Called while the machine is off and the store is locked.
pub(super) fn save_image(store: &Store, directory: &Path, image: &SavedImage) -> Result<()> {
    let destination = image_dir(store, &image.name);
    let parent = store.root().join("images");
    publish(&parent, &destination, |partial| {
        for file in [DISK, AUX, MODEL] {
            copy_file(directory, partial, file)?;
        }
        let path = partial.join(MANIFEST);
        fs::write(
            &path,
            serde_json::to_vec_pretty(image).expect("an image is plain data"),
        )
        .at("write", &path)?;
        fs::File::open(&path)
            .and_then(|file| file.sync_all())
            .at("write", &path)
    })
}

/// Writes the manifest of the image `image` again, whole or not at all. Called with the store's
/// lock held.
pub(super) fn write_manifest(store: &Store, image: &SavedImage) -> Result<()> {
    let path = image_dir(store, &image.name).join(MANIFEST);
    let partial = path.with_extension("json.new");
    fs::write(
        &partial,
        serde_json::to_vec_pretty(image).expect("an image is plain data"),
    )
    .at("write", &partial)?;
    fs::File::open(&partial)
        .and_then(|file| file.sync_all())
        .at("write", &partial)?;
    fs::rename(&partial, &path).at("write", &path)
}

/// Copies the boot files into a staged machine. Only the model and boot state belong to the
/// image. Each new machine gets its own identifier.
pub(crate) fn create_from_image(
    store: &Store,
    image: &SavedImage,
    directory: &Path,
    disk_size: u64,
    expected_model: Option<&[u8]>,
) -> Result<()> {
    check_name(&image.name)?;
    let _changing = store.lock()?;
    if saved::find(store, &image.name)?.as_ref() != Some(image) {
        return Err(Error::new(
            ErrorCode::NotFound,
            format!("The image \"{}\" changed during creation.", image.name),
        ));
    }
    let source = image_dir(store, &image.name);
    if let Some(model) = expected_model {
        let path = source.join(MODEL);
        if fs::read(&path).at("read", &path)? != model {
            return Err(Error::new(
                ErrorCode::Image,
                "This restore image selects a different Mac hardware model. Supply the original IPSW.",
            ));
        }
    }
    let size = fs::metadata(source.join(DISK)).at("read", &source)?.len();
    if size != image.disk_size || disk_size < size {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            format!("The image has a disk of {size} bytes and needs at least that much space."),
        ));
    }
    for file in [DISK, AUX, MODEL] {
        copy_file(&source, directory, file)?;
    }
    if disk_size > size {
        let disk = directory.join(DISK);
        fs::OpenOptions::new()
            .write(true)
            .open(&disk)
            .and_then(|file| file.set_len(disk_size))
            .at("grow", &disk)?;
    }
    engine::mac_new_identifier(directory)
}

pub(super) fn remove_image(store: &Store, name: &str) -> Result<()> {
    let source = image_dir(store, name);
    let trash = store.root().join("images/.deleted-macos");
    discard(&trash)?;
    fs::rename(&source, &trash).at("delete", &source)?;
    discard(&trash)
}

pub(super) fn archive_unsupported() -> Error {
    Error::new(
        ErrorCode::Unsupported,
        "macOS images can be saved and used in this store. Image archives currently support layered disks.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ImageKind, random_hex, store::GuestOs};

    #[test]
    fn a_restore_interrupted_after_the_disk_finishes_before_boot() {
        let root = std::env::temp_dir().join(format!("mac-recovery-{}", random_hex(6).unwrap()));
        let staged = root.join(RESTORE);
        fs::create_dir_all(&staged).unwrap();
        fs::write(root.join(DISK), b"restored disk").unwrap();
        fs::write(root.join(AUX), b"old firmware").unwrap();
        fs::write(staged.join(AUX), b"restored firmware").unwrap();
        recover(&root).unwrap();
        recover(&root).unwrap();
        assert_eq!(fs::read(root.join(DISK)).unwrap(), b"restored disk");
        assert_eq!(fs::read(root.join(AUX)).unwrap(), b"restored firmware");
        assert!(!staged.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saved_macs_keep_the_boot_files_and_acquire_a_new_identity() {
        let root = std::env::temp_dir().join(format!("mac-images-{}", random_hex(6).unwrap()));
        let store = Store::new(&root);
        let original = store.directory("original");
        fs::create_dir_all(&original).unwrap();
        fs::write(original.join(DISK), b"mac").unwrap();
        fs::write(original.join(AUX), b"firmware").unwrap();
        fs::write(original.join(MODEL), b"hardware").unwrap();
        fs::write(original.join("machine-identifier.bin"), b"original").unwrap();
        let image = SavedImage {
            name: "desktop".into(),
            os: GuestOs::Macos,
            mac_requirements: Some(MacRequirements {
                cpus: 2,
                memory: 4 << 30,
            }),
            kind: ImageKind::Saved,
            layer: String::new(),
            arch: "arm64".into(),
            user: "example".into(),
            disk_size: 3,
            from: "macos".into(),
            base: None,
            scripts: Vec::new(),
            key: None,
            created: 0,
        };
        save_image(&store, &original, &image).unwrap();
        assert!(
            !image_dir(&store, "desktop")
                .join("machine-identifier.bin")
                .exists()
        );
        fs::write(original.join(DISK), b"changed").unwrap();
        assert_eq!(fs::read(image_disk(&store, &image)).unwrap(), b"mac");
        saved::rename(&store, &image, "copy").unwrap();
        let image = saved::find(&store, "copy").unwrap().unwrap();
        assert_eq!(image.name, "copy");
        assert_eq!(saved::all(&store).as_slice(), std::slice::from_ref(&image));
        assert!(saved::find(&store, "desktop").unwrap().is_none());
        let staged = store.stage().unwrap();
        assert_eq!(
            create_from_image(&store, &image, &staged.directory, 4, Some(b"other model"))
                .unwrap_err()
                .code,
            ErrorCode::Image
        );
        assert!(!staged.directory.join(DISK).exists());
        assert_eq!(
            create_from_image(&store, &image, &staged.directory, 2, None)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            create_from_image(&store, &image, &staged.directory, 4, Some(b"hardware")).unwrap();
            assert_eq!(fs::read(staged.directory.join(DISK)).unwrap(), b"mac\0");
            assert_eq!(fs::read(staged.directory.join(AUX)).unwrap(), b"firmware");
            assert_eq!(fs::read(staged.directory.join(MODEL)).unwrap(), b"hardware");
            assert_ne!(
                fs::read(staged.directory.join("machine-identifier.bin")).unwrap(),
                b"original"
            );
        }
        remove_image(&store, &image.name).unwrap();
        assert!(saved::all(&store).is_empty());
        drop(staged);
        fs::remove_dir_all(root).unwrap();
    }
}
