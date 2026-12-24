use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde::Deserialize;
use zip::ZipArchive;

const CLIENT_VERSION_URL: &str = "https://clientsettings.roblox.com/v2/client-version/WindowsPlayer";
const SETUP_CDN_BASE: &str = "https://setup.rbxcdn.com";

const APP_SETTINGS_XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\
<Settings>\r\n\
\t<ContentFolder>content</ContentFolder>\r\n\
\t<BaseUrl>http://www.roblox.com</BaseUrl>\r\n\
</Settings>\r\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledVersion {
    pub version: String,
    pub exe_path: PathBuf,
}

#[derive(Debug, Clone)]
pub enum DownloadEvent {
    Progress { text: String, fraction: f32 },
    Completed { version: String, already_installed: bool },
    Canceled,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestPackage {
    pub name: String,
    pub md5: String,
    pub packed_size: u64,
    pub size: u64,
}

#[derive(Deserialize)]
struct ClientVersionResponse {
    #[serde(rename = "clientVersionUpload")]
    client_version_upload: String,
}

pub fn versions_root_dir() -> Result<PathBuf, String> {
    let appdata = std::env::var_os("APPDATA")
        .ok_or_else(|| "APPDATA environment variable is not set.".to_string())?;
    Ok(PathBuf::from(appdata).join("MultiAcc").join("versions"))
}

pub fn is_valid_version_name(version: &str) -> bool {
    let Some(suffix) = version.strip_prefix("version-") else {
        return false;
    };
    !suffix.is_empty()
        && version.len() <= 64
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn list_installed_versions() -> Vec<InstalledVersion> {
    let Ok(root) = versions_root_dir() else {
        return Vec::new();
    };
    list_installed_versions_in(&root)
}

fn list_installed_versions_in(root: &Path) -> Vec<InstalledVersion> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };

    let mut items: Vec<(SystemTime, InstalledVersion)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_valid_version_name(&name) {
            continue;
        }
        let exe_path = entry.path().join("RobloxPlayerBeta.exe");
        if !exe_path.is_file() {
            continue;
        }
        let modified = fs::metadata(&exe_path)
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        items.push((
            modified,
            InstalledVersion {
                version: name,
                exe_path,
            },
        ));
    }

    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.version.cmp(&b.1.version)));
    items.into_iter().map(|(_, v)| v).collect()
}

pub fn delete_installed_version(version: &str) -> Result<(), String> {
    if !is_valid_version_name(version) {
        return Err("Invalid portable version name.".to_string());
    }
    let dir = versions_root_dir()?.join(version);
    if !dir.exists() {
        return Err(format!("Version {version} is not installed."));
    }
    fs::remove_dir_all(&dir).map_err(|err| format!("Failed to delete {version}: {err}"))
}

pub fn package_subdir(pkg_name: &str) -> Option<&'static str> {
    match pkg_name.to_ascii_lowercase().as_str() {
        "robloxapp.zip"
        | "libraries.zip"
        | "librariesqt5.zip"
        | "redist.zip"
        | "webview2.zip" => Some(""),
        "shaders.zip" => Some("shaders"),
        "ssl.zip" => Some("ssl"),
        "content-avatar.zip" => Some(r"content\avatar"),
        "content-configs.zip" => Some(r"content\configs"),
        "content-fonts.zip" => Some(r"content\fonts"),
        "content-sky.zip" => Some(r"content\sky"),
        "content-sounds.zip" => Some(r"content\sounds"),
        "content-textures2.zip" => Some(r"content\textures"),
        "content-textures3.zip" => Some(r"PlatformContent\pc\textures"),
        "content-terrain.zip" => Some(r"PlatformContent\pc\terrain"),
        "content-platform-fonts.zip" => Some(r"PlatformContent\pc\fonts"),
        "content-platform-dictionaries.zip" => {
            Some(r"PlatformContent\pc\shared_compression_dictionaries")
        }
        "content-models.zip" => Some(r"content\models"),
        "extracontent-places.zip" => Some(r"ExtraContent\places"),
        "extracontent-luapackages.zip" => Some(r"ExtraContent\LuaPackages"),
        "extracontent-translations.zip" => Some(r"ExtraContent\translations"),
        "extracontent-models.zip" => Some(r"ExtraContent\models"),
        "extracontent-textures.zip" => Some(r"ExtraContent\textures"),
        _ => None,
    }
}

pub fn parse_pkg_manifest(text: &str) -> Result<Vec<ManifestPackage>, String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();

    let Some((first, rest)) = lines.split_first() else {
        return Err("Roblox package manifest is empty.".to_string());
    };
    if *first != "v0" {
        return Err(format!("Unsupported Roblox package manifest header: {first}"));
    }
    let (records, remainder) = rest.as_chunks::<4>();
    if !remainder.is_empty() {
        return Err("Malformed Roblox package manifest (incomplete record).".to_string());
    }

    let mut packages = Vec::with_capacity(records.len());
    for chunk in records {
        let name = chunk[0];
        if name.contains('/') || name.contains('\\') || name.contains("..") {
            return Err(format!("Unsafe package name in manifest: {name}"));
        }
        let packed_size = chunk[2]
            .parse::<u64>()
            .map_err(|_| format!("Invalid packed size for package {name}."))?;
        let size = chunk[3]
            .parse::<u64>()
            .map_err(|_| format!("Invalid unpacked size for package {name}."))?;
        packages.push(ManifestPackage {
            name: name.to_string(),
            md5: chunk[1].to_string(),
            packed_size,
            size,
        });
    }

    Ok(packages)
}

pub fn install_latest_portable(
    cancel: Arc<AtomicBool>,
    tx: Sender<DownloadEvent>,
    on_progress: impl Fn(),
) {
    let emit = |event: DownloadEvent| {
        let _ = tx.send(event);
        on_progress();
    };

    match run_install(&cancel, &emit) {
        Ok(Some((version, already_installed))) => {
            emit(DownloadEvent::Completed {
                version,
                already_installed,
            });
        }
        Ok(None) => emit(DownloadEvent::Canceled),
        Err(err) => emit(DownloadEvent::Failed(err)),
    }
}

fn build_download_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(180))
        .redirect(Policy::none())
        .build()
        .map_err(|_| "Failed to initialize download HTTP client.".to_string())
}

fn run_install(
    cancel: &AtomicBool,
    emit: &impl Fn(DownloadEvent),
) -> Result<Option<(String, bool)>, String> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }

    emit(DownloadEvent::Progress {
        text: "Checking latest Roblox WindowsPlayer version...".to_string(),
        fraction: 0.02,
    });

    let client = build_download_client()?;
    let version = fetch_latest_version(&client)?;

    let versions_root = versions_root_dir()?;
    fs::create_dir_all(&versions_root)
        .map_err(|err| format!("Failed to create versions directory: {err}"))?;

    let final_dir = versions_root.join(&version);
    if final_dir.join("RobloxPlayerBeta.exe").is_file()
        && final_dir.join("AppSettings.xml").is_file()
        && final_dir.join("RobloxPlayerBeta.dll").is_file()
    {
        return Ok(Some((version, true)));
    }

    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }

    emit(DownloadEvent::Progress {
        text: format!("Fetching package manifest for {version}..."),
        fraction: 0.05,
    });

    let manifest_url = format!("{SETUP_CDN_BASE}/{version}-rbxPkgManifest.txt");
    let manifest_resp = client
        .get(&manifest_url)
        .send()
        .map_err(|_| "Failed to download Roblox package manifest.".to_string())?;
    if manifest_resp.status() != StatusCode::OK {
        return Err(format!(
            "setup.rbxcdn.com returned HTTP {} for package manifest.",
            manifest_resp.status().as_u16()
        ));
    }
    let manifest_text = manifest_resp
        .text()
        .map_err(|_| "Failed to read Roblox package manifest.".to_string())?;

    let all_packages = parse_pkg_manifest(&manifest_text)?;
    let selected: Vec<(ManifestPackage, &'static str)> = all_packages
        .into_iter()
        .filter_map(|pkg| package_subdir(&pkg.name).map(|sub| (pkg, sub)))
        .collect();

    if selected.is_empty() {
        return Err("No downloadable WindowsPlayer packages found in manifest.".to_string());
    }

    let staging_dir = versions_root.join(format!("_staging_{version}"));
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir_all(&staging_dir)
        .map_err(|err| format!("Failed to create staging directory: {err}"))?;

    let outcome = download_and_extract_all(
        &client,
        &version,
        &selected,
        &staging_dir,
        cancel,
        emit,
    );

    match outcome {
        Ok(true) => {
            let _ = fs::remove_dir_all(&staging_dir);
            return Ok(None);
        }
        Err(err) => {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(err);
        }
        Ok(false) => {}
    }

    fs::write(staging_dir.join("AppSettings.xml"), APP_SETTINGS_XML).map_err(|err| {
        let _ = fs::remove_dir_all(&staging_dir);
        format!("Failed to write AppSettings.xml: {err}")
    })?;

    if !staging_dir.join("RobloxPlayerBeta.exe").is_file() {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err("Downloaded build is missing RobloxPlayerBeta.exe.".to_string());
    }

    if final_dir.exists() {
        let _ = fs::remove_dir_all(&final_dir);
    }
    fs::rename(&staging_dir, &final_dir).map_err(|err| {
        let _ = fs::remove_dir_all(&staging_dir);
        format!("Failed to finalize portable version directory: {err}")
    })?;

    emit(DownloadEvent::Progress {
        text: format!("Installed {version}"),
        fraction: 1.0,
    });

    Ok(Some((version, false)))
}

fn fetch_latest_version(client: &Client) -> Result<String, String> {
    let resp = client
        .get(CLIENT_VERSION_URL)
        .send()
        .map_err(|_| "Failed to reach clientsettings.roblox.com.".to_string())?;
    if resp.status() != StatusCode::OK {
        return Err(format!(
            "clientsettings.roblox.com returned HTTP {}.",
            resp.status().as_u16()
        ));
    }
    let parsed: ClientVersionResponse = resp
        .json()
        .map_err(|_| "Unexpected response from clientsettings.roblox.com.".to_string())?;
    let version = parsed.client_version_upload.trim().to_string();
    if !is_valid_version_name(&version) {
        return Err("Roblox returned an invalid version identifier.".to_string());
    }
    Ok(version)
}

fn download_and_extract_all(
    client: &Client,
    version: &str,
    packages: &[(ManifestPackage, &'static str)],
    staging_dir: &Path,
    cancel: &AtomicBool,
    emit: &impl Fn(DownloadEvent),
) -> Result<bool, String> {
    let total_bytes: u64 = packages.iter().map(|(p, _)| p.packed_size.max(1)).sum();
    let mut completed_bytes: u64 = 0;
    let total_pkgs = packages.len();
    let tmp_zip = staging_dir.join("_pkg.tmp.zip");

    for (idx, (pkg, subdir)) in packages.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            let _ = fs::remove_file(&tmp_zip);
            return Ok(true);
        }

        let pkg_num = idx + 1;
        let url = format!("{SETUP_CDN_BASE}/{version}-{}", pkg.name);
        let mut resp = client
            .get(&url)
            .send()
            .map_err(|_| format!("Failed to download {}.", pkg.name))?;
        if resp.status() != StatusCode::OK {
            return Err(format!(
                "setup.rbxcdn.com returned HTTP {} for {}.",
                resp.status().as_u16(),
                pkg.name
            ));
        }

        let mut file = File::create(&tmp_zip)
            .map_err(|err| format!("Failed to create temporary archive: {err}"))?;
        let mut buf = [0u8; 64 * 1024];
        let mut pkg_downloaded: u64 = 0;
        let mut last_emit_bytes: u64 = 0;

        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(file);
                let _ = fs::remove_file(&tmp_zip);
                return Ok(true);
            }
            let n = resp
                .read(&mut buf)
                .map_err(|_| format!("Interrupted while downloading {}.", pkg.name))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])
                .map_err(|err| format!("Disk write error for {}: {err}", pkg.name))?;
            pkg_downloaded = pkg_downloaded.saturating_add(n as u64);

            if pkg_downloaded.saturating_sub(last_emit_bytes) >= 512 * 1024 {
                last_emit_bytes = pkg_downloaded;
                let overall = completed_bytes.saturating_add(pkg_downloaded.min(pkg.packed_size));
                let fraction = 0.08 + 0.87 * ((overall as f64 / total_bytes.max(1) as f64) as f32);
                emit(DownloadEvent::Progress {
                    text: format!("Downloading {pkg_num}/{total_pkgs}: {}...", pkg.name),
                    fraction: fraction.clamp(0.08, 0.95),
                });
            }
        }
        drop(file);

        completed_bytes = completed_bytes.saturating_add(pkg.packed_size.max(1));
        let fraction = 0.08 + 0.87 * ((completed_bytes as f64 / total_bytes.max(1) as f64) as f32);
        emit(DownloadEvent::Progress {
            text: format!("Extracting {pkg_num}/{total_pkgs}: {}...", pkg.name),
            fraction: fraction.clamp(0.08, 0.96),
        });

        let target_dir = if subdir.is_empty() {
            staging_dir.to_path_buf()
        } else {
            staging_dir.join(subdir)
        };
        let canceled = extract_zip_safely(&tmp_zip, &target_dir, cancel)?;
        let _ = fs::remove_file(&tmp_zip);
        if canceled {
            return Ok(true);
        }
    }

    Ok(false)
}

fn extract_zip_safely(
    zip_path: &Path,
    dest_dir: &Path,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    fs::create_dir_all(dest_dir)
        .map_err(|err| format!("Failed to create extraction directory: {err}"))?;
    let file = File::open(zip_path).map_err(|err| format!("Failed to open archive: {err}"))?;
    let mut archive = ZipArchive::new(BufReader::new(file))
        .map_err(|_| "Downloaded package is not a valid ZIP archive.".to_string())?;

    for i in 0..archive.len() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(true);
        }
        let mut entry = archive
            .by_index(i)
            .map_err(|_| "Failed to read entry from ZIP archive.".to_string())?;
        let Some(rel_path) = entry.enclosed_name() else {
            continue;
        };
        let out_path = dest_dir.join(rel_path);

        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|err| format!("Failed to create extracted folder: {err}"))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|err| format!("Failed to create parent folder: {err}"))?;
            }
            let mut out_file = File::create(&out_path)
                .map_err(|err| format!("Failed to create extracted file: {err}"))?;
            io::copy(&mut entry, &mut out_file)
                .map_err(|err| format!("Failed to extract archive file: {err}"))?;
        }
    }

    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::{is_valid_version_name, package_subdir, parse_pkg_manifest};

    #[test]
    fn manifest_parsing_reads_v0_records() -> Result<(), String> {
        let sample = "v0\r\n\
RobloxApp.zip\r\n\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\r\n\
1024\r\n\
2048\r\n\
content-textures3.zip\r\n\
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\r\n\
512\r\n\
1024\r\n\
RobloxPlayerLauncher.exe\r\n\
cccccccccccccccccccccccccccccccc\r\n\
100\r\n\
100\r\n";
        let pkgs = parse_pkg_manifest(sample)?;
        assert_eq!(pkgs.len(), 3);
        assert_eq!(pkgs[0].name, "RobloxApp.zip");
        assert_eq!(pkgs[0].packed_size, 1024);
        assert_eq!(pkgs[0].size, 2048);
        assert_eq!(pkgs[1].name, "content-textures3.zip");
        assert_eq!(pkgs[2].name, "RobloxPlayerLauncher.exe");

        assert!(parse_pkg_manifest("v1\nRobloxApp.zip\na\n1\n2\n").is_err());
        assert!(parse_pkg_manifest("v0\nRobloxApp.zip\na\n1\n").is_err());
        Ok(())
    }

    #[test]
    fn package_subdir_maps_official_packages_and_skips_installers() {
        assert_eq!(package_subdir("RobloxApp.zip"), Some(""));
        assert_eq!(package_subdir("Libraries.zip"), Some(""));
        assert_eq!(package_subdir("LibrariesQt5.zip"), Some(""));
        assert_eq!(package_subdir("redist.zip"), Some(""));
        assert_eq!(package_subdir("WebView2.zip"), Some(""));
        assert_eq!(package_subdir("shaders.zip"), Some("shaders"));
        assert_eq!(package_subdir("ssl.zip"), Some("ssl"));
        assert_eq!(
            package_subdir("content-textures3.zip"),
            Some(r"PlatformContent\pc\textures")
        );
        assert_eq!(
            package_subdir("content-platform-dictionaries.zip"),
            Some(r"PlatformContent\pc\shared_compression_dictionaries")
        );
        assert_eq!(
            package_subdir("extracontent-luapackages.zip"),
            Some(r"ExtraContent\LuaPackages")
        );
        assert_eq!(package_subdir("RobloxPlayerLauncher.exe"), None);
        assert_eq!(package_subdir("RobloxPlayerInstaller.exe"), None);
        assert_eq!(package_subdir("WebView2RuntimeInstaller.zip"), None);
    }

    #[test]
    fn version_name_validation_rejects_traversal() {
        assert!(is_valid_version_name("version-c1f9d027352b4852"));
        assert!(!is_valid_version_name("version-"));
        assert!(!is_valid_version_name("c1f9d027352b4852"));
        assert!(!is_valid_version_name("version-../evil"));
        assert!(!is_valid_version_name("version-foo\\bar"));
        assert!(!is_valid_version_name("version-foo bar"));
    }
}
