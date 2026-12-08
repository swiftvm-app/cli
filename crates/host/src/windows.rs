//! What a Windows machine installs itself with: Microsoft's disc, downloaded or given, the
//! drivers of virtio-win and OpenSSH, which are downloaded, and a disc of this machine's own,
//! `seed.iso`, whose `autounattend.xml` answers every question of Windows' setup.
//!
//! Setup copies the seed disc's files to `C:\Windows\Setup\Scripts`, and runs its script once it
//! is over, as Windows does with `SetupComplete.cmd`: before anyone signs in, as SYSTEM. The script
//! installs the drivers, OpenSSH and the agent, which the host then reaches and takes as the sign
//! that the installation is done.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use proto::NAME;

use crate::download::{Digest, Wanted};
use crate::images::{ARCH, Algorithm};
use crate::{Context, Error, ErrorCode, Result, iso};

/// What setup installs unless told otherwise: the image of Microsoft's disc of this name.
pub(crate) const DEFAULT_EDITION: &str = "Windows 11 Pro";

/// The drivers of QEMU's devices for Windows, from the Fedora project, of a version that is
/// known to work. The disc holds them for every Windows and every processor.
pub(crate) const DRIVERS: Wanted<'static> = Wanted {
    url: "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/archive-virtio/virtio-win-0.1.302-1/virtio-win-0.1.302.iso",
    folder: "windows",
    file_name: "virtio-win-0.1.302.iso",
    algorithm: Algorithm::Sha256,
    digest: Digest::Known("303f7ae40dad495d6ae474fdc571df58958a4dbc5c37a522d80f9a203867949d"),
};

/// Microsoft's OpenSSH for Windows, which `ssh` signs in with. Windows has it only as a feature
/// to download from Windows Update, which a machine may not reach while it installs.
pub(crate) const OPENSSH: Wanted<'static> = if cfg!(target_arch = "aarch64") {
    Wanted {
        url: "https://github.com/PowerShell/Win32-OpenSSH/releases/download/10.4.0.0p1-Preview/OpenSSH-ARM64-v10.4.0.0.msi",
        folder: "windows",
        file_name: "OpenSSH-ARM64-v10.4.0.0.msi",
        algorithm: Algorithm::Sha256,
        digest: Digest::Known("75fa139d8975eedb706d9180f454e2148af09d417692825f383fe00610b00e21"),
    }
} else {
    Wanted {
        url: "https://github.com/PowerShell/Win32-OpenSSH/releases/download/10.4.0.0p1-Preview/OpenSSH-Win64-v10.4.0.0.msi",
        folder: "windows",
        file_name: "OpenSSH-Win64-v10.4.0.0.msi",
        algorithm: Algorithm::Sha256,
        digest: Digest::Known("788d8643464a01eb63640a2fd746f9ed23d106b5a901a35f88dc8cd40e446ac9"),
    }
};

/// The script that sets Windows up once its setup is over.
const SETUP: &str = include_str!("../guest/windows/setup.ps1");
/// What runs it: Windows runs this file, from where setup copied it, once it is over.
const SETUP_COMPLETE: &str = "@echo off\r\n\
powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0@NAME@-setup.ps1\" > \"%~dp0@NAME@-setup.log\" 2>&1\r\n";

/// Microsoft's keys that install an edition without activating it, for the editions that ask
/// for one. Windows is activated with a key of the user's own later.
const GENERIC_KEYS: [(&str, &str); 6] = [
    ("Windows 11 Home", "YTMG3-N6DKC-DKB77-7M9GH-8HVX7"),
    ("Windows 11 Pro", "VK7JG-NPHTM-C97JM-9MPGT-3V66T"),
    ("Windows 11 Pro for Workstations", "DXG7C-N36C4-C4HTG-X4T3X-2YV77"),
    ("Windows 11 Education", "YNMGQ-8RYV3-4PGQ3-C8XTP-7CFBY"),
    ("Windows 11 Pro Education", "8PTT6-RNW4C-6V7J2-C2D3X-MHBPB"),
    ("Windows 11 Enterprise", "XGVPP-NMH47-7TTHJ-W3FW7-8HV2C"),
];

/// Names that Windows keeps for accounts of its own.
const RESERVED_USERS: [&str; 5] = [
    "administrator",
    "guest",
    "defaultaccount",
    "wdagutilityaccount",
    "system",
];

/// What is wrong with `user` as the name of a Windows account, besides what is wrong with it as
/// any guest's ([`seed::check_user`](crate::seed::check_user)).
pub(crate) fn check_user(user: &str) -> Result<()> {
    if user.len() > 20 {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            format!("\"{user}\" can't be a Windows account's name: use at most 20 characters."),
        ));
    }
    if RESERVED_USERS.contains(&user) {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            format!("\"{user}\" is the name of an account that Windows has already. Choose another."),
        ));
    }
    Ok(())
}

/// The name that Windows gives the computer, after the machine's: at most 15 letters, digits
/// and hyphens, which can't all be digits.
pub(crate) fn computer_name(machine: &str) -> String {
    let name: String = machine
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
        .take(15)
        .collect();
    let name = name.trim_matches('-');
    if name.is_empty() || name.bytes().all(|byte| byte.is_ascii_digit()) {
        let mut prefixed = format!("win-{name}");
        prefixed.truncate(15);
        return prefixed.trim_end_matches('-').to_string();
    }
    name.to_string()
}

/// The language Microsoft's disc at `path` sets Windows up in, such as `en-US`, which the answers
/// to its setup must name: the one in the disc's label, `CCCOMA_A64FRE_FR-FR_DV9`, or US English
/// when the label doesn't say.
pub(crate) fn iso_language(path: &Path) -> Result<String> {
    let mut descriptor = [0; 72];
    let mut file = std::fs::File::open(path).at("open", path)?;
    // The primary volume descriptor, the first, holds the label.
    file.seek(SeekFrom::Start(16 * 2048)).at("read", path)?;
    let read =
        file.read_exact(&mut descriptor).is_ok() && descriptor[0] == 1 && &descriptor[1..6] == b"CD001";
    let label = if read {
        String::from_utf8_lossy(&descriptor[40..72]).into_owned()
    } else {
        String::new()
    };
    Ok(label_language(&label).unwrap_or_else(|| "en-US".to_string()))
}

/// The language tag in a disc's label, written as tags are: `SR-LATN-RS` is `sr-Latn-RS`. A
/// language, then perhaps a script, then a region.
fn label_language(label: &str) -> Option<String> {
    let letters = |piece: &str, lengths: std::ops::RangeInclusive<usize>| {
        lengths.contains(&piece.len()) && piece.bytes().all(|byte| byte.is_ascii_alphabetic())
    };
    let region = |piece: &str| {
        letters(piece, 2..=2) || piece.len() == 3 && piece.bytes().all(|byte| byte.is_ascii_digit())
    };
    label.trim().split('_').find_map(|part| {
        let (language, script, place) = match part.split('-').collect::<Vec<_>>()[..] {
            [language, place] => (language, None, place),
            [language, script, place] if letters(script, 4..=4) => (language, Some(script), place),
            _ => return None,
        };
        if !letters(language, 2..=3) || !region(place) {
            return None;
        }
        let mut tag = language.to_ascii_lowercase();
        if let Some(script) = script {
            tag.push('-');
            tag.push_str(&script[..1].to_ascii_uppercase());
            tag.push_str(&script[1..].to_ascii_lowercase());
        }
        tag.push('-');
        tag.push_str(&place.to_ascii_uppercase());
        Some(tag)
    })
}

/// The processor that Microsoft's disc at `path` is for, as this library calls them: `arm64` or
/// `x86-64`. Found in the boot image that a UEFI computer starts the disc from. `None` when the
/// disc has one that doesn't say.
pub(crate) fn iso_architecture(path: &Path) -> Result<Option<&'static str>> {
    const SECTOR: u64 = 2048;
    let not_a_disc = || {
        Error::new(
            ErrorCode::InvalidArgument,
            format!(
                "{} isn't a disc that a UEFI computer can start from. Give an ISO of Windows 11.",
                path.display()
            ),
        )
    };
    let mut file = std::fs::File::open(path).at("open", path)?;
    let mut read_at = |offset: u64, buffer: &mut [u8]| -> Result<usize> {
        file.seek(SeekFrom::Start(offset)).at("read", path)?;
        let mut filled = 0;
        while filled < buffer.len() {
            match file.read(&mut buffer[filled..]).at("read", path)? {
                0 => break,
                count => filled += count,
            }
        }
        Ok(filled)
    };
    // The El Torito boot record, the second descriptor, says where the boot catalog is.
    let mut record = [0; 2048];
    if read_at(17 * SECTOR, &mut record)? < 0x4B
        || record[0] != 0
        || &record[1..6] != b"CD001"
        || !record[7..].starts_with(b"EL TORITO SPECIFICATION")
    {
        return Err(not_a_disc());
    }
    let catalog = u32::from_le_bytes(record[0x47..0x4B].try_into().unwrap()) as u64;
    let mut entries = [0; 2048];
    let length = read_at(catalog * SECTOR, &mut entries)?;
    let entries = &entries[..length];
    // The validation entry says which system the default entry, the next, is for. Section
    // headers say so for the entries that follow them.
    let entries: &[[u8; 32]] = entries.as_chunks::<32>().0;
    let mut images = Vec::new();
    if entries.len() >= 2 && entries[0][0] == 1 {
        let mut platform = entries[0][1];
        for entry in &entries[1..] {
            match entry[0] {
                0x90 | 0x91 => platform = entry[1],
                0x88 if platform == 0xEF => {
                    images.push(u32::from_le_bytes(entry[8..12].try_into().unwrap()) as u64);
                }
                _ => {}
            }
        }
    }
    if images.is_empty() {
        return Err(not_a_disc());
    }
    // The UEFI boot image is a FAT file system: the boot loader's short name is in it.
    let mut image = vec![0; 4 << 20];
    for start in images {
        let length = read_at(start * SECTOR, &mut image)?;
        let image = &image[..length];
        let has = |name: &[u8]| image.windows(name.len()).any(|window| window == name);
        if has(b"BOOTAA64EFI") {
            return Ok(Some("arm64"));
        }
        if has(b"BOOTX64 EFI") {
            return Ok(Some("x86-64"));
        }
    }
    Ok(None)
}

/// Fails unless Microsoft's disc at `path` is for this computer's processor.
pub(crate) fn check_iso(path: &Path) -> Result<()> {
    match iso_architecture(path)? {
        Some(arch) if arch != ARCH => Err(Error::new(
            ErrorCode::Unsupported,
            format!(
                "{} is Windows for {arch} processors, and this computer's is {ARCH}. Microsoft offers Windows 11 for {ARCH} at {}.",
                path.display(),
                crate::microsoft::download_page()
            ),
        )),
        _ => Ok(()),
    }
}

/// Text that goes in XML as it is.
fn xml(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

/// What the seed disc of a Windows machine holds.
pub(crate) struct Seed<'a> {
    pub computer_name: &'a str,
    pub user: &'a str,
    pub password: &'a str,
    /// The name of the image on Microsoft's disc to install.
    pub edition: &'a str,
    /// The language that disc sets Windows up in, such as `en-US` ([`iso_language`]).
    pub language: &'a str,
    pub agent: &'a [u8],
    pub openssh: &'a [u8],
}

impl Seed<'_> {
    /// The answers to Windows' setup.
    pub fn autounattend(&self) -> String {
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "amd64"
        };
        let component = |name: &str, body: &str| {
            format!(
                "<component name=\"{name}\" processorArchitecture=\"{arch}\" publicKeyToken=\"31bf3856ad364e35\" language=\"neutral\" versionScope=\"nonSxS\">\n{body}\n</component>"
            )
        };
        // Windows 11's setup checks for a TPM, Secure Boot and more memory than a machine may
        // have. Setup is told to skip those checks, as Microsoft lets labs do.
        let bypasses = ["BypassTPMCheck", "BypassSecureBootCheck", "BypassRAMCheck", "BypassCPUCheck", "BypassStorageCheck"]
            .iter()
            .enumerate()
            .map(|(index, check)| {
                format!(
                    "<RunSynchronousCommand wcm:action=\"add\"><Order>{}</Order><Path>reg.exe add HKLM\\SYSTEM\\Setup\\LabConfig /v {check} /t REG_DWORD /d 1 /f</Path></RunSynchronousCommand>",
                    index + 1
                )
            })
            .collect::<String>();
        let key = GENERIC_KEYS
            .iter()
            .find(|(edition, _)| *edition == self.edition)
            .map_or_else(String::new, |(_, key)| {
                format!("<ProductKey><Key>{key}</Key><WillShowUI>Never</WillShowUI></ProductKey>")
            });
        // Setup stops to ask unless these name a language that the disc has.
        let language = xml(self.language);
        let locales = format!(
            "<InputLocale>{language}</InputLocale><SystemLocale>{language}</SystemLocale>\
             <UILanguage>{language}</UILanguage><UserLocale>{language}</UserLocale>"
        );
        let windows_pe = [
            component(
                "Microsoft-Windows-International-Core-WinPE",
                &format!("<SetupUILanguage><UILanguage>{language}</UILanguage></SetupUILanguage>{locales}"),
            ),
            component(
                "Microsoft-Windows-Setup",
                &format!(
                    "<RunSynchronous>{bypasses}</RunSynchronous>\
                     <DiskConfiguration><WillShowUI>OnError</WillShowUI><Disk wcm:action=\"add\"><DiskID>0</DiskID><WillWipeDisk>true</WillWipeDisk>\
                     <CreatePartitions>\
                     <CreatePartition wcm:action=\"add\"><Order>1</Order><Type>EFI</Type><Size>260</Size></CreatePartition>\
                     <CreatePartition wcm:action=\"add\"><Order>2</Order><Type>MSR</Type><Size>16</Size></CreatePartition>\
                     <CreatePartition wcm:action=\"add\"><Order>3</Order><Type>Primary</Type><Extend>true</Extend></CreatePartition>\
                     </CreatePartitions><ModifyPartitions>\
                     <ModifyPartition wcm:action=\"add\"><Order>1</Order><PartitionID>1</PartitionID><Format>FAT32</Format><Label>System</Label></ModifyPartition>\
                     <ModifyPartition wcm:action=\"add\"><Order>2</Order><PartitionID>2</PartitionID></ModifyPartition>\
                     <ModifyPartition wcm:action=\"add\"><Order>3</Order><PartitionID>3</PartitionID><Format>NTFS</Format><Label>Windows</Label><Letter>C</Letter></ModifyPartition>\
                     </ModifyPartitions></Disk></DiskConfiguration>\
                     <ImageInstall><OSImage><InstallFrom><MetaData wcm:action=\"add\"><Key>/IMAGE/NAME</Key><Value>{}</Value></MetaData></InstallFrom>\
                     <InstallTo><DiskID>0</DiskID><PartitionID>3</PartitionID></InstallTo><WillShowUI>OnError</WillShowUI></OSImage></ImageInstall>\
                     <UserData><AcceptEula>true</AcceptEula>{key}</UserData>",
                    xml(self.edition)
                ),
            ),
        ]
        .join("\n");
        // While the new system is set up for this computer: the seed disc's files go where
        // Windows runs SetupComplete.cmd from once setup is over.
        let copy = format!(
            "cmd.exe /c for %d in (D E F G H I J K L M N O P Q R S T U V W X Y Z) do if exist %d:\\{NAME}-setup.ps1 xcopy /y /q %d:\\* C:\\Windows\\Setup\\Scripts\\"
        );
        let specialize = [
            component(
                "Microsoft-Windows-Shell-Setup",
                &format!(
                    "<ComputerName>{}</ComputerName><TimeZone>UTC</TimeZone>",
                    xml(self.computer_name)
                ),
            ),
            component(
                "Microsoft-Windows-Deployment",
                &format!(
                    "<RunSynchronous><RunSynchronousCommand wcm:action=\"add\"><Order>1</Order><Path>{}</Path></RunSynchronousCommand></RunSynchronous>",
                    xml(&copy)
                ),
            ),
        ]
        .join("\n");
        // The account logs in on its own, at every start: the guest's desktop is the screen of
        // whoever is logged in, and a login screen has no parts for a program to read or work.
        const AUTO_LOGONS: u32 = 999_999_999;
        let oobe = [
            component("Microsoft-Windows-International-Core", &locales),
            component(
                "Microsoft-Windows-Shell-Setup",
                &format!(
                    "<AutoLogon><Enabled>true</Enabled><Username>{user}</Username>\
                     <Password><Value>{password}</Value><PlainText>true</PlainText></Password>\
                     <LogonCount>{AUTO_LOGONS}</LogonCount></AutoLogon>\
                     <OOBE><HideEULAPage>true</HideEULAPage><HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>\
                     <HideOnlineAccountScreens>true</HideOnlineAccountScreens><HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>\
                     <ProtectYourPC>3</ProtectYourPC></OOBE>\
                     <UserAccounts><LocalAccounts><LocalAccount wcm:action=\"add\">\
                     <Name>{user}</Name><DisplayName>{user}</DisplayName><Group>Administrators</Group>\
                     <Password><Value>{password}</Value><PlainText>true</PlainText></Password>\
                     </LocalAccount></LocalAccounts></UserAccounts>",
                    user = xml(self.user),
                    password = xml(self.password),
                ),
            ),
        ]
        .join("\n");
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
             <unattend xmlns=\"urn:schemas-microsoft-com:unattend\" xmlns:wcm=\"http://schemas.microsoft.com/WMIConfig/2002/State\">\n\
             <settings pass=\"windowsPE\">\n{windows_pe}\n</settings>\n\
             <settings pass=\"specialize\">\n{specialize}\n</settings>\n\
             <settings pass=\"oobeSystem\">\n{oobe}\n</settings>\n\
             </unattend>\n"
        )
    }

    /// The files of the disc.
    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        let script = SETUP.replace("@NAME@", NAME).replace('\n', "\r\n");
        BTreeMap::from([
            ("autounattend.xml".to_string(), self.autounattend().into_bytes()),
            (format!("{NAME}-setup.ps1"), script.into_bytes()),
            (
                "SetupComplete.cmd".to_string(),
                SETUP_COMPLETE.replace("@NAME@", NAME).into_bytes(),
            ),
            (format!("{NAME}-agent.exe"), self.agent.to_vec()),
            ("openssh.msi".to_string(), self.openssh.to_vec()),
        ])
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        iso::write(path, &format!("{NAME}-SETUP").to_ascii_uppercase(), &self.files())
    }
}

/// What the seed disc of a machine made from the image of an installed Windows holds: who the
/// machine is. Windows is installed on its disk already, with the account of the machine that
/// the image was saved from, so the disc only says what the agent renames the computer to, and
/// which machine this is. The agent notes the instance that it has set the system up as, and sets
/// it up again only for another.
pub(crate) struct Identity<'a> {
    /// The machine's ID, which no other machine has.
    pub instance: &'a str,
    pub computer_name: &'a str,
}

impl Identity<'_> {
    /// The name of its file on the disc. The agent looks for it.
    pub fn file_name() -> String {
        format!("{NAME}-identity.json")
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        let text = serde_json::json!({ "instance": self.instance, "computer_name": self.computer_name });
        let files = BTreeMap::from([(Self::file_name(), text.to_string().into_bytes())]);
        iso::write(path, &format!("{NAME}-IDENTITY").to_ascii_uppercase(), &files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computer_names_follow_windows_rules() {
        assert_eq!(computer_name("dev"), "dev");
        assert_eq!(computer_name("a-very-long-machine-name"), "a-very-long-mac");
        assert_eq!(computer_name("123"), "win-123");
        assert_eq!(computer_name("windows-11-pro-"), "windows-11-pro");
    }

    #[test]
    fn a_disc_that_names_a_machine_holds_one_file() {
        let path = std::env::temp_dir().join(format!("{NAME}-identity-test-{}.iso", std::process::id()));
        Identity {
            instance: "0123",
            computer_name: "dev",
        }
        .write(&path)
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        // Joliet names the file in UCS-2, which is what Windows reads.
        let name: Vec<u8> = Identity::file_name()
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        assert!(bytes.windows(name.len()).any(|window| window == name));
        assert!(text.contains(r#""computer_name":"dev""#) && text.contains(r#""instance":"0123""#));
    }

    #[test]
    fn windows_accounts_are_checked() {
        assert!(check_user("dev").is_ok());
        assert!(check_user("administrator").is_err());
        assert!(check_user("a-name-longer-than-twenty").is_err());
    }

    #[test]
    fn the_answers_are_escaped_and_complete() {
        let seed = Seed {
            computer_name: "dev",
            user: "dev",
            password: "p<&>\"'",
            edition: DEFAULT_EDITION,
            language: "fr-FR",
            agent: b"agent",
            openssh: b"msi",
        };
        let answers = seed.autounattend();
        // In the language of the disc, everywhere, and nowhere in another.
        assert_eq!(answers.matches("<UILanguage>fr-FR</UILanguage>").count(), 3);
        assert_eq!(answers.matches("<UserLocale>fr-FR</UserLocale>").count(), 2);
        assert!(!answers.contains("en-US"));
        // The password is the account's, and the automatic login's.
        assert_eq!(
            answers
                .matches("<Value>p&lt;&amp;&gt;&quot;&apos;</Value>")
                .count(),
            2
        );
        assert!(
            answers
                .contains("<AutoLogon><Enabled>true</Enabled><Username>dev</Username><Password><Value>p&lt;")
        );
        assert!(answers.contains("<LogonCount>999999999</LogonCount>"));
        assert!(answers.contains("<Key>VK7JG-NPHTM-C97JM-9MPGT-3V66T</Key>"));
        assert!(answers.contains("BypassTPMCheck"));
        assert!(answers.contains("<ComputerName>dev</ComputerName>"));
        assert!(answers.contains(&format!("{NAME}-setup.ps1 xcopy")));
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "amd64"
        };
        assert!(answers.contains(&format!("processorArchitecture=\"{arch}\"")));
        // Every element that is opened is closed.
        for tag in [
            "settings",
            "component",
            "UserData",
            "DiskConfiguration",
            "LocalAccount",
            "AutoLogon",
        ] {
            let opened =
                answers.matches(&format!("<{tag}>")).count() + answers.matches(&format!("<{tag} ")).count();
            assert_eq!(opened, answers.matches(&format!("</{tag}>")).count(), "{tag}");
        }
        let files = seed.files();
        assert!(files.contains_key("autounattend.xml") && files.contains_key("SetupComplete.cmd"));
        let script = String::from_utf8(files[&format!("{NAME}-setup.ps1")].clone()).unwrap();
        assert!(!script.contains("@NAME@") && script.contains("\r\n"));
        // An edition without a generic key has none.
        let other = Seed {
            edition: "Windows 11 IoT Enterprise",
            ..seed
        };
        assert!(!other.autounattend().contains("<ProductKey>"));
    }

    /// A disc with an El Torito catalog whose UEFI image has `loader` in it.
    fn disc(loader: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "{NAME}-iso-test-{}-{}.iso",
            std::process::id(),
            loader.len()
        ));
        let mut bytes = vec![0; 2048 * 24];
        let record = &mut bytes[17 * 2048..18 * 2048];
        record[1..6].copy_from_slice(b"CD001");
        record[6] = 1;
        record[7..30].copy_from_slice(b"EL TORITO SPECIFICATION");
        record[0x47..0x4B].copy_from_slice(&20u32.to_le_bytes());
        let catalog = &mut bytes[20 * 2048..21 * 2048];
        // Validation entry for BIOS, a default entry, then a final section for UEFI.
        catalog[0] = 1;
        catalog[0x1E] = 0x55;
        catalog[0x1F] = 0xAA;
        catalog[32] = 0x88;
        catalog[32 + 8..32 + 12].copy_from_slice(&21u32.to_le_bytes());
        catalog[64] = 0x91;
        catalog[65] = 0xEF;
        catalog[96] = 0x88;
        catalog[96 + 8..96 + 12].copy_from_slice(&22u32.to_le_bytes());
        bytes[22 * 2048 + 100..22 * 2048 + 100 + loader.len()].copy_from_slice(loader);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn the_processor_of_a_disc_is_found() {
        let arm = disc(b"BOOTAA64EFI");
        let x86 = disc(b"BOOTX64 EFI.");
        let neither = disc(b"");
        assert_eq!(iso_architecture(&arm).unwrap(), Some("arm64"));
        assert_eq!(iso_architecture(&x86).unwrap(), Some("x86-64"));
        assert_eq!(iso_architecture(&neither).unwrap(), None);
        let not_bootable =
            std::env::temp_dir().join(format!("{NAME}-not-bootable-{}.iso", std::process::id()));
        std::fs::write(&not_bootable, vec![0; 2048 * 20]).unwrap();
        assert!(iso_architecture(&not_bootable).is_err());
        for path in [arm, x86, neither, not_bootable] {
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn the_language_of_a_disc_is_in_its_label() {
        assert_eq!(
            label_language("CCCOMA_A64FRE_EN-US_DV9").as_deref(),
            Some("en-US")
        );
        assert_eq!(
            label_language("CCCOMA_X64FRE_FR-FR_DV9      ").as_deref(),
            Some("fr-FR")
        );
        assert_eq!(
            label_language("CCCOMA_X64FRE_ZH-CN_DV9").as_deref(),
            Some("zh-CN")
        );
        assert_eq!(
            label_language("CCCOMA_A64FRE_SR-LATN-RS_DV9").as_deref(),
            Some("sr-Latn-RS")
        );
        assert_eq!(
            label_language("CCCOMA_X64FRE_ES-MX_DV9").as_deref(),
            Some("es-MX")
        );
        assert_eq!(label_language("WIN11"), None);
        assert_eq!(label_language("MY-DISC-2024"), None);
        assert_eq!(label_language("ES-419_X").as_deref(), Some("es-419"));
        assert_eq!(label_language("X64-FRE"), None);
        assert_eq!(label_language(""), None);

        // Read from the primary volume descriptor, and US English without one.
        // Loaders of lengths of their own: each length is a file of its own.
        let labelled = disc(b"a labelled disc");
        let mut bytes = std::fs::read(&labelled).unwrap();
        let descriptor = &mut bytes[16 * 2048..17 * 2048];
        descriptor[0] = 1;
        descriptor[1..6].copy_from_slice(b"CD001");
        descriptor[40..72].copy_from_slice(b"CCCOMA_A64FRE_DE-DE_DV9         ");
        std::fs::write(&labelled, bytes).unwrap();
        assert_eq!(iso_language(&labelled).unwrap(), "de-DE");
        let unlabelled = disc(b"an unlabelled disc");
        assert_eq!(iso_language(&unlabelled).unwrap(), "en-US");
        for path in [labelled, unlabelled] {
            std::fs::remove_file(path).unwrap();
        }
    }
}
