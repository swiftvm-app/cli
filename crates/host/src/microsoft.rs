//! Windows 11 as Microsoft offers it for download today, for this computer's processor.
//!
//! Microsoft's download page hands out a link that works for a day, and only to a session that a
//! browser seems to have made: this asks the way the page's scripts do, in the order they do it.
//! The page also lists the SHA-256 of the disc in each language, which the download is checked
//! against.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::download::{self, Digest, Wanted};
use crate::images::{ARCH, Algorithm};
use crate::{Error, ErrorCode, NAME, Result};

/// Microsoft turns away what doesn't look like a browser.
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
const CUSTOMER: &str = "560dc9f3-1aa5-4a2f-b63c-9e18f8d0e175";
const PROFILE: &str = "606624d44113";

/// The page for this computer's processor, and the product edition it offered when this was
/// written, for when the page can't be read.
struct Page {
    address: &'static str,
    edition: &'static str,
    /// What the name of the edition's option says.
    marks: &'static str,
}

const PAGE: Page = if cfg!(target_arch = "aarch64") {
    Page {
        address: "https://www.microsoft.com/en-us/software-download/windows11arm64",
        edition: "3816",
        marks: "Arm64",
    }
} else {
    Page {
        address: "https://www.microsoft.com/en-us/software-download/windows11",
        edition: "3813",
        marks: "x64",
    }
};

/// Where people download Windows 11 for this computer's processor.
pub(crate) fn download_page() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "https://www.microsoft.com/software-download/windows11arm64"
    } else {
        "https://www.microsoft.com/software-download/windows11"
    }
}

/// The languages Microsoft offers Windows 11 in, by its names for them, with the language tags
/// that ask for each. A tag with a region comes before the language without one.
const LANGUAGES: &[(&str, &str)] = &[
    ("en-US", "English"),
    ("en", "English (United Kingdom)"),
    ("pt-BR", "Brazilian Portuguese"),
    ("pt", "Portuguese"),
    ("fr-CA", "French Canadian"),
    ("fr", "French"),
    ("es-MX", "Spanish (Mexico)"),
    ("es", "Spanish"),
    ("zh-Hans", "Chinese (Simplified)"),
    ("zh-Hant", "Chinese (Traditional)"),
    ("zh-CN", "Chinese (Simplified)"),
    ("zh-SG", "Chinese (Simplified)"),
    ("zh-TW", "Chinese (Traditional)"),
    ("zh-HK", "Chinese (Traditional)"),
    ("zh", "Chinese (Simplified)"),
    ("sr-Latn", "Serbian Latin"),
    ("sr", "Serbian Latin"),
    ("ar", "Arabic"),
    ("bg", "Bulgarian"),
    ("hr", "Croatian"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("nl", "Dutch"),
    ("et", "Estonian"),
    ("fi", "Finnish"),
    ("de", "German"),
    ("el", "Greek"),
    ("he", "Hebrew"),
    ("hu", "Hungarian"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("lv", "Latvian"),
    ("lt", "Lithuanian"),
    ("nb", "Norwegian"),
    ("no", "Norwegian"),
    ("pl", "Polish"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("sv", "Swedish"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
];

/// Windows as Microsoft offers it today, in one language.
pub(crate) struct Release {
    /// A link that works for a day.
    url: String,
    /// The disc's name in Microsoft's link, such as `Windows11_Client_x64_fr-fr_26300_9457.iso`,
    /// which stays the same while the release does.
    file_name: String,
    sha256: String,
}

impl Release {
    /// The disc, to download into the cache. Its link changes every day, and the copy in the
    /// cache stays good for as long as its checksum is the one Microsoft lists.
    pub(crate) fn wanted(&self) -> Wanted<'_> {
        Wanted {
            url: &self.url,
            folder: "windows",
            file_name: &self.file_name,
            algorithm: Algorithm::Sha256,
            digest: Digest::Known(&self.sha256),
        }
    }
}

/// Microsoft's name for `language`, unless it offers Windows in no such language. It is one of
/// Microsoft's names for them, such as `French`, or a language tag, such as `fr` or `pt-BR`.
pub(crate) fn language_name(language: &str) -> Result<&'static str> {
    if let Some(name) = named_language(language) {
        return Ok(name);
    }
    let mut names: Vec<&str> = LANGUAGES.iter().map(|(_, name)| *name).collect();
    names.sort_unstable();
    names.dedup();
    Err(Error::new(
        ErrorCode::InvalidArgument,
        format!(
            "Microsoft offers Windows in no language called \"{language}\". Use one of {}, or a language tag such as fr.",
            names.join(", ")
        ),
    ))
}

/// Microsoft's name for `language`, given by that name or by a language tag, if it offers it.
fn named_language(language: &str) -> Option<&'static str> {
    let language = language.trim();
    if let Some((_, name)) = LANGUAGES
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case(language))
    {
        return Some(name);
    }
    let tag = language.replace('_', "-");
    let tag = plain_english(&tag);
    LANGUAGES
        .iter()
        .find(|(prefix, _)| tag_is(tag, prefix))
        .map(|(_, name)| *name)
}

/// English without a country is the English of `English`, not of its wider world.
fn plain_english(tag: &str) -> &str {
    if tag.eq_ignore_ascii_case("en") {
        "en-US"
    } else {
        tag
    }
}

/// Whether the language tag `tag` is `prefix`, or a narrower one of it.
fn tag_is(tag: &str, prefix: &str) -> bool {
    tag.eq_ignore_ascii_case(prefix)
        || tag.len() > prefix.len()
            && tag.as_bytes()[prefix.len()] == b'-'
            && tag[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// The languages the user prefers, as language tags, most preferred first: those of macOS, or on
/// Linux those of the locale's variables.
fn preferred_languages() -> Vec<String> {
    let mut tags = Vec::new();
    if cfg!(target_os = "macos")
        && let Ok(output) = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleLanguages"])
            .stderr(std::process::Stdio::null())
            .output()
        && output.status.success()
    {
        tags.extend(apple_languages(&String::from_utf8_lossy(&output.stdout)));
    }
    for variable in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(variable) {
            tags.extend(value.split(':').filter_map(locale_tag));
        }
    }
    tags
}

/// The language tags in what `defaults read -g AppleLanguages` writes: `("en-US", "fr-CA")`.
fn apple_languages(listing: &str) -> Vec<String> {
    listing
        .split(['(', ')', ',', '\n'])
        .map(|item| item.trim().trim_matches('"').trim())
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// The language tag of a locale such as `pt_BR.UTF-8`, or none for `C` and `POSIX`.
fn locale_tag(locale: &str) -> Option<String> {
    let language = locale.split(['.', '@']).next()?.trim();
    (!language.is_empty() && language != "C" && language != "POSIX").then(|| language.replace('_', "-"))
}

/// The first of the language tags `preferred` that Microsoft offers Windows in, among
/// `available`, by its name for it, or English if none is.
fn sku_language<'a>(preferred: &[String], available: &[&'a str]) -> Option<&'a str> {
    for tag in preferred {
        let tag = plain_english(tag);
        for (prefix, name) in LANGUAGES {
            if tag_is(tag, prefix)
                && let Some(found) = available.iter().find(|available| *available == name)
            {
                return Some(found);
            }
        }
    }
    available
        .iter()
        .find(|name| **name == "English")
        .or(available.first())
        .copied()
}

/// Asks Microsoft for a link to Windows 11 for this computer's processor, in `language` if one
/// was given, or else in the first of the user's languages that it has.
pub(crate) fn latest(language: Option<&str>) -> Result<Release> {
    let asked = language.map(language_name).transpose()?;
    let client = Client::new();
    let page = client.text(PAGE.address, None)?;
    let edition = product_edition(&page).unwrap_or_else(|| PAGE.edition.to_string());
    let checksums = checksums(&page);
    let session = session()?;

    // What the page's scripts would do in a browser, in the order they do it.
    let fingerprint = client.text(
        &format!("https://ov-df.microsoft.com/mdt.js?instanceId={CUSTOMER}&PageId=si&session_id={session}"),
        None,
    )?;
    if let Some(address) = fingerprint_address(&fingerprint, SystemTime::now()) {
        _ = client.text(&address, None);
    }
    _ = client.text(
        &format!("https://vlscppe.microsoft.com/tags?org_id=y6jn8c31&session_id={session}"),
        None,
    );

    let skus = client.json(
        &connector(
            "getskuinformationbyproductedition",
            &[("ProductEditionId", &edition), ("SKU", "undefined")],
            &session,
        ),
        None,
    )?;
    refused_in(&skus)?;
    let available: Vec<(&str, &str)> = skus["Skus"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|sku| Some((sku["Id"].as_str()?, sku["Language"].as_str()?)))
        .collect();
    let names: Vec<&str> = available.iter().map(|(_, name)| *name).collect();
    // A language asked for is that one or none, never another.
    let language = match asked {
        Some(asked) => names.iter().copied().find(|name| *name == asked).ok_or_else(|| {
            Error::new(
                ErrorCode::Download,
                format!("Microsoft doesn't offer Windows in {asked} today. {}", instead()),
            )
        })?,
        None => sku_language(&preferred_languages(), &names).ok_or_else(unexpected)?,
    };
    let (sku, _) = available
        .iter()
        .find(|(_, name)| *name == language)
        .ok_or_else(unexpected)?;
    // Before the link, which is what Microsoft counts: without a checksum it is of no use.
    let sha256 = checksum_for(&checksums, language).ok_or_else(|| {
        Error::new(
            ErrorCode::Download,
            format!(
                "Microsoft's download page lists no checksum for Windows in {language}, so {NAME} can't check the download. {}",
                instead()
            ),
        )
    })?;

    let links = client.json(
        &connector(
            "GetProductDownloadLinksBySku",
            &[("productEditionId", "undefined"), ("SKU", sku)],
            &session,
        ),
        Some(download_page()),
    )?;
    refused_in(&links)?;
    let option = &links["ProductDownloadOptions"][0];
    let url = option["Uri"].as_str().ok_or_else(unexpected)?.to_string();
    let file_name = disc_name(&url).ok_or_else(unexpected)?;
    Ok(Release {
        url,
        file_name,
        sha256,
    })
}

/// What to do when Microsoft doesn't hand out Windows.
fn instead() -> String {
    format!(
        "Download Windows 11 for {ARCH} at {}, and create the machine from it with --iso <file>.",
        download_page()
    )
}

fn refused(reason: &str) -> Error {
    Error::new(
        ErrorCode::Download,
        format!(
            "Microsoft didn't let {NAME} download Windows ({}). This often happens over a VPN, or after many downloads in a short time. {}",
            reason.trim().trim_end_matches('.'),
            instead()
        ),
    )
}

fn unreachable(why: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorCode::Download,
        format!("Couldn't reach Microsoft's download page ({why}). {}", instead()),
    )
}

fn unexpected() -> Error {
    Error::new(
        ErrorCode::Download,
        format!(
            "Microsoft's download page answered in a way {NAME} doesn't understand. {}",
            instead()
        ),
    )
}

/// Fails with Microsoft's own words if its answer says it refused.
fn refused_in(answer: &Value) -> Result<()> {
    let errors = answer["Errors"]
        .as_array()
        .or_else(|| answer["ValidationContainer"]["Errors"].as_array());
    match errors.and_then(|errors| errors.first()) {
        Some(first) => Err(refused(
            first["Value"]
                .as_str()
                .or_else(|| first["Key"].as_str())
                .unwrap_or("no reason given"),
        )),
        None => Ok(()),
    }
}

fn connector(method: &str, parameters: &[(&str, &str)], session: &str) -> String {
    let mut parameters = parameters.to_vec();
    parameters.sort_unstable();
    let mut query = format!("profile={PROFILE}");
    for (name, value) in parameters.iter().chain(&[
        ("friendlyFileName", "undefined"),
        ("Locale", "en-US"),
        ("sessionID", session),
    ]) {
        query.push_str(&format!("&{name}={}", query_value(value)));
    }
    format!("https://www.microsoft.com/software-download-connector/api/{method}?{query}")
}

/// `value`, as it goes in a query.
fn query_value(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (byte as char).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// A session of the page's own kind: a random UUID, as a browser makes it.
fn session() -> Result<String> {
    let hex = crate::random_hex(16)?;
    Ok(format!(
        "{}-{}-4{}-a{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    ))
}

/// The product edition the page lets people pick: the value of its option for this processor's
/// ISO.
fn product_edition(page: &str) -> Option<String> {
    page.split("<option value=\"").skip(1).find_map(|option| {
        let (value, rest) = option.split_once("\">")?;
        let label = rest.split('<').next()?;
        (label.contains(PAGE.marks) && !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| value.to_string())
    })
}

/// The page's table of the disc's SHA-256 in each language, by the language as the table names
/// it, such as `English  64-bit`.
fn checksums(page: &str) -> Vec<(String, String)> {
    page.split("<tr><td>")
        .skip(1)
        .filter_map(|row| {
            let (language, rest) = row.split_once("</td><td>")?;
            let digest = rest.split('<').next()?.trim();
            (digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
                .then(|| (language.trim().to_string(), digest.to_ascii_lowercase()))
        })
        .collect()
}

/// The checksum of the disc in `language`, as Microsoft names it for a download, in the table
/// that names it otherwise: `Chinese (Simplified)` there is `Chinese Simplified  64-bit` here.
fn checksum_for(checksums: &[(String, String)], language: &str) -> Option<String> {
    let key = |name: &str| -> String {
        let name = name.trim();
        let name = name.strip_suffix("64-bit").unwrap_or(name);
        let name = if name.trim() == "English (United Kingdom)" {
            "English International"
        } else {
            name
        };
        name.replace(['(', ')'], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase()
    };
    let wanted = key(language);
    checksums
        .iter()
        .find(|(name, _)| key(name) == wanted)
        .map(|(_, digest)| digest.clone())
}

/// The disc's name in Microsoft's link to it, if it is a plain one.
fn disc_name(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?;
    let name = path.rsplit('/').next()?;
    let plain = name.len() > 4
        && name.to_ascii_lowercase().ends_with(".iso")
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    plain.then(|| name.to_string())
}

/// Where the page's fingerprint script would send a browser, with the time it would add.
fn fingerprint_address(script: &str, now: SystemTime) -> Option<String> {
    let address = script.split_once("url:\"")?.1.split('"').next()?;
    let ticks = script.split_once("rticks=\"+")?.1;
    let ticks: String = ticks.chars().take_while(char::is_ascii_digit).collect();
    if address.is_empty() || ticks.is_empty() {
        return None;
    }
    let milliseconds = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    Some(format!("{address}&mdt={milliseconds}&rticks={ticks}"))
}

/// Asks the way a browser does.
struct Client {
    agent: ureq::Agent,
}

impl Client {
    fn new() -> Self {
        Self {
            agent: download::agent(),
        }
    }

    fn text(&self, url: &str, referer: Option<&str>) -> Result<String> {
        let mut request = self
            .agent
            .get(url)
            .header("User-Agent", USER_AGENT)
            .header("Accept-Language", "en-US,en;q=0.9");
        if let Some(referer) = referer {
            request = request.header("Referer", referer);
        }
        let mut response = request.call().map_err(unreachable)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(refused(&format!("HTTP {status}")));
        }
        response
            .body_mut()
            .with_config()
            .limit(16 << 20)
            .read_to_string()
            .map_err(unreachable)
    }

    fn json(&self, url: &str, referer: Option<&str>) -> Result<Value> {
        let text = self.text(url, referer)?;
        serde_json::from_str::<Value>(&text)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(unexpected)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_edition_and_checksums_are_read_from_the_page() {
        let page = format!(
            "<select><option value=\"\" selected>Select</option>\
             <option value=\"{}\">Windows 11 (multi-edition ISO for {}) </option></select>\
             <table><tbody><tr><th>Country Locale</th><th>Hash Code</th></tr>\
             <tr><td>English  64-bit</td><td>8992F2D2CFD2FA647E579E9EB31FC21F34DA8333C29B6170FDE17D2ED6623E9C</td></tr>\
             <tr><td>Chinese Simplified  64-bit</td><td>{}</td></tr>\
             <tr><td>English International  64-bit</td><td>{}</td></tr>\
             <tr><td>Spanish (Mexico) 64-bit</td><td>{}</td></tr>\
             <tr><td>Broken</td><td>not a checksum</td></tr></tbody></table>",
            PAGE.edition,
            PAGE.marks,
            "1".repeat(64),
            "2".repeat(64),
            "3".repeat(64),
        );
        assert_eq!(product_edition(&page).as_deref(), Some(PAGE.edition));
        let checksums = checksums(&page);
        assert_eq!(checksums.len(), 4);
        assert_eq!(
            checksum_for(&checksums, "English").as_deref(),
            Some("8992f2d2cfd2fa647e579e9eb31fc21f34da8333c29b6170fde17d2ed6623e9c")
        );
        assert_eq!(
            checksum_for(&checksums, "Chinese (Simplified)"),
            Some("1".repeat(64))
        );
        assert_eq!(
            checksum_for(&checksums, "English (United Kingdom)"),
            Some("2".repeat(64))
        );
        assert_eq!(checksum_for(&checksums, "Spanish (Mexico)"), Some("3".repeat(64)));
        assert_eq!(checksum_for(&checksums, "French"), None);
        assert_eq!(product_edition("<option value=\"9\">Windows 10</option>"), None);
    }

    #[test]
    fn languages_are_chosen_as_the_user_prefers() {
        let available = [
            "English",
            "English (United Kingdom)",
            "French",
            "French Canadian",
            "Brazilian Portuguese",
        ];
        let tags = |tags: &[&str]| tags.iter().map(|tag| tag.to_string()).collect::<Vec<_>>();
        assert_eq!(
            sku_language(&tags(&["fr-CA", "en-US"]), &available),
            Some("French Canadian")
        );
        assert_eq!(sku_language(&tags(&["fr-FR"]), &available), Some("French"));
        assert_eq!(
            sku_language(&tags(&["pt-BR"]), &available),
            Some("Brazilian Portuguese")
        );
        assert_eq!(
            sku_language(&tags(&["en-GB"]), &available),
            Some("English (United Kingdom)")
        );
        assert_eq!(
            sku_language(&tags(&["en-AU"]), &available),
            Some("English (United Kingdom)")
        );
        assert_eq!(sku_language(&tags(&["en"]), &available), Some("English"));
        // Nothing the user prefers is offered: English.
        assert_eq!(
            sku_language(&tags(&["ja-JP", "pt-PT"]), &available),
            Some("English")
        );
        assert_eq!(sku_language(&[], &available), Some("English"));
        assert_eq!(sku_language(&[], &["German"]), Some("German"));
        assert_eq!(sku_language(&[], &[]), None);
    }

    #[test]
    fn a_language_is_given_by_name_or_by_tag() {
        // Every name is itself, in any case.
        for (_, name) in LANGUAGES {
            assert_eq!(language_name(name).unwrap(), *name);
            assert_eq!(language_name(&name.to_ascii_uppercase()).unwrap(), *name);
        }
        for (tag, name) in [
            ("en", "English"),
            ("en-US", "English"),
            ("en-GB", "English (United Kingdom)"),
            ("en-AU", "English (United Kingdom)"),
            ("fr", "French"),
            ("fr-CA", "French Canadian"),
            ("pt_BR", "Brazilian Portuguese"),
            ("de-AT", "German"),
            ("zh-TW", "Chinese (Traditional)"),
            ("sr-Latn-RS", "Serbian Latin"),
        ] {
            assert_eq!(language_name(tag).unwrap(), name, "{tag}");
        }
        assert!(language_name("e").is_err());
        assert_eq!(
            language_name("Klingon").unwrap_err().code,
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn the_systems_languages_are_read_as_tags() {
        assert_eq!(
            apple_languages("(\n    \"en-US\",\n    \"fr-CA\"\n)\n"),
            ["en-US", "fr-CA"]
        );
        assert_eq!(apple_languages("(\n)\n"), Vec::<String>::new());
        assert_eq!(locale_tag("pt_BR.UTF-8").as_deref(), Some("pt-BR"));
        assert_eq!(locale_tag("sr_RS@latin").as_deref(), Some("sr-RS"));
        assert_eq!(locale_tag("C.UTF-8"), None);
        assert_eq!(locale_tag("POSIX"), None);
        assert_eq!(locale_tag(""), None);
    }

    #[test]
    fn microsofts_answers_are_read() {
        let refused = serde_json::json!({"Errors": [{"Key": "ErrorSettings.SentinelReject", "Value": "Sentinel marked this request as rejected."}]});
        let error = refused_in(&refused).unwrap_err();
        assert_eq!(error.code, ErrorCode::Download);
        assert!(
            error
                .message
                .contains("(Sentinel marked this request as rejected)")
        );
        assert!(error.message.contains("--iso"));
        let nested = serde_json::json!({"ValidationContainer": {"Errors": [{"Key": "Blocked"}]}});
        assert!(refused_in(&nested).unwrap_err().message.contains("(Blocked)"));
        assert!(refused_in(&serde_json::json!({"Errors": [], "Skus": []})).is_ok());

        assert_eq!(
            disc_name("https://software.download.prss.microsoft.com/dbazure/Windows11_Client_x64_fr-fr_26300_9457.iso?t=1&e=2&h=abc").as_deref(),
            Some("Windows11_Client_x64_fr-fr_26300_9457.iso")
        );
        assert_eq!(disc_name("https://example.com/../x.iso/"), None);
        assert_eq!(disc_name("https://example.com/a%2F..iso"), None);
        assert_eq!(disc_name("https://example.com/setup.exe"), None);

        let script =
            "var a={url:\"https://fpt.microsoft.com/tags?session_id=s\",x:1};b=\"&rticks=\"+1795546478123;";
        let now = UNIX_EPOCH + Duration::from_millis(1_800_000_000_000);
        assert_eq!(
            fingerprint_address(script, now).as_deref(),
            Some("https://fpt.microsoft.com/tags?session_id=s&mdt=1800000000000&rticks=1795546478123")
        );
        assert_eq!(fingerprint_address("nothing here", now), None);

        let session = session().unwrap();
        assert_eq!(session.len(), 36);
        assert_eq!(session.as_bytes()[14], b'4');
        let address = connector(
            "GetProductDownloadLinksBySku",
            &[("SKU", "27162"), ("productEditionId", "undefined")],
            "s",
        );
        assert_eq!(
            address,
            "https://www.microsoft.com/software-download-connector/api/GetProductDownloadLinksBySku?profile=606624d44113&SKU=27162&productEditionId=undefined&friendlyFileName=undefined&Locale=en-US&sessionID=s"
        );
        assert_eq!(query_value("a b&c"), "a%20b%26c");
    }
}
