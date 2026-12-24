//! Download, cache and inject the Better xCloud userscript.

use crate::i18n::tr;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use ureq::config::Config;
use ureq::tls::{TlsConfig, TlsProvider};
use ureq::Agent;

use crate::atomic_file::{tmp_path, write_atomic};
use crate::ipc::BxScriptStatus;

/// GitHub API endpoint used to discover the latest release.
pub const RELEASE_API_URL: &str =
    "https://api.github.com/repos/redphx/better-xcloud/releases/latest";
/// Stable fallback download URL for the userscript.
pub const DOWNLOAD_URL: &str =
    "https://github.com/redphx/better-xcloud/releases/latest/download/better-xcloud.user.js";
/// Filename of the cached userscript.
pub const SCRIPT_FILENAME: &str = "better-xcloud.user.js";
/// Filename of the cached metadata.
pub const META_FILENAME: &str = "better-xcloud.meta.json";

const USER_AGENT: &str = concat!("the-box/", env!("CARGO_PKG_VERSION"));
const REQUEST_TIMEOUT_SECS: u64 = 25;
const MAX_SCRIPT_BYTES: u64 = 8 * 1024 * 1024;
const MIN_SCRIPT_BYTES: usize = 10_000;
const AUTO_UPDATE_INTERVAL_SECS: u64 = 86_400;

/// Metadata persisted next to the cached userscript.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BxMeta {
    /// Release tag the script was downloaded from.
    pub version: String,
    /// Download time as a Unix timestamp.
    pub downloaded_at_unix: u64,
    /// Script size in bytes.
    pub bytes: usize,
}

/// Returns true when `script` looks like a complete Better xCloud userscript.
fn is_valid_script(script: &str) -> bool {
    if script.len() <= MIN_SCRIPT_BYTES || script.len() as u64 > MAX_SCRIPT_BYTES {
        return false;
    }
    script.contains("Better xCloud") || script.contains("BX_FLAGS")
}

fn read_meta(scripts_dir: &Path) -> Option<BxMeta> {
    std::fs::read_to_string(scripts_dir.join(META_FILENAME))
        .ok()
        .and_then(|raw| serde_json::from_str::<BxMeta>(&raw).ok())
}

/// Returns the current status of the cached userscript.
pub fn get_status(scripts_dir: &Path) -> BxScriptStatus {
    let script_path = scripts_dir.join(SCRIPT_FILENAME);
    let Some(script) = load_cached_script(scripts_dir) else {
        let last_error = if script_path.exists() {
            tr(
                "el script de Better xCloud en caché no es válido",
                "Invalid cached Better xCloud script",
                "O script do Better xCloud em cache é inválido",
            )
            .to_string()
        } else {
            tr(
                "no hay ningún script de Better xCloud en caché",
                "No cached Better xCloud script",
                "Nenhum script do Better xCloud em cache",
            )
            .to_string()
        };
        return BxScriptStatus {
            installed: false,
            version: None,
            path: None,
            updating: false,
            last_error: Some(last_error),
        };
    };

    // Only expose the cached version when the metadata matches the script on
    // disk; otherwise report the script as installed but versionless so the
    // updater can refresh it.
    let version = read_meta(scripts_dir)
        .filter(|meta| meta.bytes == script.len())
        .map(|meta| meta.version);

    BxScriptStatus {
        installed: true,
        version,
        path: Some(script_path.to_string_lossy().into_owned()),
        updating: false,
        last_error: None,
    }
}

/// Returns the cached userscript source, if it exists and is valid.
pub fn load_cached_script(scripts_dir: &Path) -> Option<String> {
    let script = std::fs::read_to_string(scripts_dir.join(SCRIPT_FILENAME)).ok()?;
    is_valid_script(&script).then_some(script)
}

/// Returns true when the cached script is missing/invalid or its metadata is
/// older than 24 hours (or absent), so the updater should check GitHub.
pub fn auto_update_due(scripts_dir: &Path) -> bool {
    let Some(script) = load_cached_script(scripts_dir) else {
        return true;
    };
    let Some(meta) = read_meta(scripts_dir) else {
        return true;
    };
    if meta.bytes != script.len() {
        return true;
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    now.saturating_sub(meta.downloaded_at_unix) > AUTO_UPDATE_INTERVAL_SECS
}

/// Downloads the latest Better xCloud release and stores it in `scripts_dir`.
///
/// The script and its metadata are written atomically, so a failed download
/// never corrupts a previously cached copy.
pub fn download_or_update(scripts_dir: &Path) -> Result<BxScriptStatus, String> {
    let agent = build_agent();

    let (version, download_url) =
        fetch_release(&agent).unwrap_or_else(|_| ("latest".to_string(), DOWNLOAD_URL.to_string()));

    let mut response = agent
        .get(&download_url)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|err| {
            format!(
                "{}: {err}",
                tr(
                    "no se pudo descargar Better xCloud",
                    "Could not download Better xCloud",
                    "Não foi possível baixar o Better xCloud"
                )
            )
        })?;

    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_SCRIPT_BYTES)
        .read_to_string()
        .map_err(|err| {
            format!(
                "{}: {err}",
                tr(
                    "respuesta inválida de Better xCloud",
                    "Invalid Better xCloud response",
                    "Resposta inválida do Better xCloud"
                )
            )
        })?;

    if !is_valid_script(&body) {
        if body.len() <= MIN_SCRIPT_BYTES {
            return Err(format!(
                "{} ({} bytes)",
                tr(
                    "El script de Better xCloud es demasiado corto",
                    "Better xCloud script is too short",
                    "O script do Better xCloud é muito curto"
                ),
                body.len()
            ));
        }
        return Err(tr(
            "el script descargado no parece ser Better xCloud",
            "The downloaded script is not recognized as Better xCloud",
            "O script baixado não foi reconhecido como Better xCloud",
        )
        .to_string());
    }

    std::fs::create_dir_all(scripts_dir).map_err(|err| {
        format!(
            "{} {}: {err}",
            tr(
                "No se pudo crear",
                "Could not create",
                "Não foi possível criar"
            ),
            scripts_dir.display()
        )
    })?;

    let meta = BxMeta {
        version: version.clone(),
        downloaded_at_unix: unix_now(),
        bytes: body.len(),
    };
    let meta_json = serde_json::to_vec_pretty(&meta).map_err(|err| {
        format!(
            "{}: {err}",
            tr(
                "no se pudo serializar la metadata",
                "Could not serialize metadata",
                "Não foi possível serializar os metadados"
            )
        )
    })?;

    let script_path = scripts_dir.join(SCRIPT_FILENAME);
    let meta_path = scripts_dir.join(META_FILENAME);
    let script_tmp = tmp_path(&script_path);
    let meta_tmp = tmp_path(&meta_path);

    // Stage both files before touching the cached pair.
    if let Err(err) = std::fs::write(&script_tmp, body.as_bytes()) {
        let _ = std::fs::remove_file(&script_tmp);
        let _ = std::fs::remove_file(&meta_tmp);
        return Err(format!(
            "{}: {err}",
            tr(
                "no se pudo guardar el script",
                "Could not save script",
                "Não foi possível salvar o script"
            )
        ));
    }
    if let Err(err) = std::fs::write(&meta_tmp, &meta_json) {
        let _ = std::fs::remove_file(&script_tmp);
        let _ = std::fs::remove_file(&meta_tmp);
        return Err(format!(
            "{}: {err}",
            tr(
                "no se pudo guardar la metadata",
                "Could not save metadata",
                "Não foi possível salvar os metadados"
            )
        ));
    }

    let previous_script = std::fs::read(&script_path).ok();
    if let Err(err) = std::fs::rename(&script_tmp, &script_path) {
        let _ = std::fs::remove_file(&script_tmp);
        let _ = std::fs::remove_file(&meta_tmp);
        return Err(format!(
            "{}: {err}",
            tr(
                "no se pudo guardar el script",
                "Could not save script",
                "Não foi possível salvar o script"
            )
        ));
    }
    if let Err(err) = std::fs::rename(&meta_tmp, &meta_path) {
        let _ = std::fs::remove_file(&meta_tmp);
        // Restore the previous script so a stale metadata file cannot be
        // paired with a freshly written script.
        match previous_script {
            Some(previous) => {
                let _ = write_atomic(&script_path, &previous);
            }
            None => {
                let _ = std::fs::remove_file(&script_path);
            }
        }
        return Err(format!(
            "{}: {err}",
            tr(
                "no se pudo guardar la metadata",
                "Could not save metadata",
                "Não foi possível salvar os metadados"
            )
        ));
    }

    Ok(BxScriptStatus {
        installed: true,
        version: Some(version),
        path: Some(script_path.to_string_lossy().into_owned()),
        updating: false,
        last_error: None,
    })
}

/// Wraps the raw userscript in an IIFE that only runs on the classic
/// `www.xbox.com` portal when the app is configured for it.
///
/// Defers execution until `document.documentElement` exists so Better xCloud's
/// initial `addCss()` call succeeds even when injected at `document-created`.
pub fn wrap_better_xcloud_for_webview(raw_script: &str) -> String {
    format!(
        concat!(
            "(function () {{\n",
            "  if (window !== window.top) return;\n",
            "  var config = window.__THE_BOX_CONFIG__;\n",
            "  if (!config || config.portal_mode !== 'classic_better_xcloud') return;\n",
            "  if (location.hostname !== 'www.xbox.com') return;\n",
            "  var path = location.pathname;\n",
            "  if (!/^\\/(?:[^/]+\\/)?play(?:\\/|$)/i.test(path) && !/^\\/[^/]+\\/auth\\/msa(?:\\/|$)/i.test(path)) return;\n",
            "  window.__THE_BOX_BX_ACTIVE__ = true;\n",
            "  var ran = false;\n",
            "  function runBx() {{\n",
            "    if (ran || !document.documentElement) return;\n",
            "    ran = true;\n",
            "    try {{\n",
            "{script}\n",
            "    }} catch (err) {{\n",
            "      console.error('[the-box] Better xCloud runtime error', err);\n",
            "      window.__THE_BOX_BX_ACTIVE__ = false;\n",
            "    }}\n",
            "  }}\n",
            "  if (document.documentElement) {{\n",
            "    runBx();\n",
            "  }} else {{\n",
            "    try {{\n",
            "      var obs = new MutationObserver(function () {{\n",
            "        if (document.documentElement) {{\n",
            "          obs.disconnect();\n",
            "          runBx();\n",
            "        }}\n",
            "      }});\n",
            "      obs.observe(document, {{ childList: true }});\n",
            "    }} catch (e) {{}}\n",
            "    document.addEventListener('DOMContentLoaded', runBx, {{ once: true }});\n",
            "  }}\n",
            "}})();\n"
        ),
        script = raw_script
    )
}

#[derive(Debug, Deserialize)]
struct ReleaseInfo {
    tag_name: Option<String>,
    assets: Option<Vec<ReleaseAsset>>,
}

#[derive(Debug, Deserialize)]
struct ReleaseAsset {
    name: Option<String>,
    browser_download_url: Option<String>,
}

pub(crate) fn build_agent() -> Agent {
    let config = Config::builder()
        .timeout_global(Some(Duration::from_secs(REQUEST_TIMEOUT_SECS)))
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .build(),
        )
        .build();
    config.new_agent()
}

fn is_trusted_download_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "github.com" | "objects.githubusercontent.com" | "release-assets.githubusercontent.com"
    )
}

fn fetch_release(agent: &Agent) -> Result<(String, String), String> {
    let mut response = agent
        .get(RELEASE_API_URL)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| format!("release API: {err}"))?;

    let release: ReleaseInfo = response
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_json()
        .map_err(|err| format!("release JSON: {err}"))?;

    let version = release.tag_name.unwrap_or_else(|| "latest".to_string());
    let download_url = release
        .assets
        .unwrap_or_default()
        .into_iter()
        .find(|asset| asset.name.as_deref() == Some(SCRIPT_FILENAME))
        .and_then(|asset| asset.browser_download_url)
        .filter(|url| is_trusted_download_url(url))
        .unwrap_or_else(|| DOWNLOAD_URL.to_string());

    Ok((version, download_url))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir() -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("the-box-bx-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn valid_script() -> String {
        format!(
            "// Better xCloud\nconsole.log('BX_FLAGS');\n// {}\n",
            "padding ".repeat(MIN_SCRIPT_BYTES / 8 + 16)
        )
    }

    fn write_valid_script(dir: &Path) -> String {
        let script = valid_script();
        std::fs::write(dir.join(SCRIPT_FILENAME), &script).unwrap();
        script
    }

    fn write_meta(dir: &Path, meta: &BxMeta) {
        std::fs::write(dir.join(META_FILENAME), serde_json::to_vec(meta).unwrap()).unwrap();
    }

    fn recent_unix_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    #[test]
    fn status_is_empty_without_a_script() {
        let dir = temp_dir();
        let status = get_status(&dir);
        assert!(!status.installed);
        assert!(status.version.is_none());
        assert!(status.path.is_none());
        assert!(!status.updating);
        assert!(status.last_error.is_some());
        assert!(load_cached_script(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_reports_cached_script_and_metadata() {
        let dir = temp_dir();
        let script_path = dir.join(SCRIPT_FILENAME);
        let script = write_valid_script(&dir);
        let meta = BxMeta {
            version: "v9.9.9".to_string(),
            downloaded_at_unix: 1_700_000_000,
            bytes: script.len(),
        };
        write_meta(&dir, &meta);

        let status = get_status(&dir);
        assert!(status.installed);
        assert_eq!(status.version.as_deref(), Some("v9.9.9"));
        assert_eq!(
            status.path.as_deref(),
            Some(script_path.to_string_lossy().as_ref())
        );
        assert!(!status.updating);
        assert!(status.last_error.is_none());

        let cached = load_cached_script(&dir).unwrap();
        assert!(cached.contains("Better xCloud"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_tolerates_corrupt_metadata() {
        let dir = temp_dir();
        write_valid_script(&dir);
        std::fs::write(dir.join(META_FILENAME), "{not json").unwrap();

        let status = get_status(&dir);
        assert!(status.installed);
        assert!(status.version.is_none());
        assert!(status.last_error.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_or_corrupt_script_is_not_installed() {
        let dir = temp_dir();

        // Too short even though it contains a marker.
        std::fs::write(dir.join(SCRIPT_FILENAME), "// Better xCloud\n").unwrap();
        let status = get_status(&dir);
        assert!(!status.installed);
        assert!(status.version.is_none());
        assert!(status.path.is_none());
        assert!(status.last_error.is_some());
        assert!(load_cached_script(&dir).is_none());

        // Long enough but missing the expected markers.
        let corrupt = "x".repeat(MIN_SCRIPT_BYTES + 100);
        std::fs::write(dir.join(SCRIPT_FILENAME), corrupt).unwrap();
        let status = get_status(&dir);
        assert!(!status.installed);
        assert!(status.version.is_none());
        assert!(status.path.is_none());
        assert!(status.last_error.is_some());
        assert!(load_cached_script(&dir).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mismatched_metadata_hides_version_but_keeps_script_installed() {
        let dir = temp_dir();
        let script = write_valid_script(&dir);
        write_meta(
            &dir,
            &BxMeta {
                version: "v1.2.3".to_string(),
                downloaded_at_unix: recent_unix_now(),
                bytes: script.len() + 1,
            },
        );

        let status = get_status(&dir);
        assert!(status.installed);
        assert!(status.version.is_none());
        assert!(status.path.is_some());
        assert!(status.last_error.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_update_due_depends_on_script_and_metadata_age() {
        let dir = temp_dir();
        assert!(auto_update_due(&dir));

        let script = write_valid_script(&dir);
        assert!(auto_update_due(&dir));

        let recent = BxMeta {
            version: "v2.0.0".to_string(),
            downloaded_at_unix: recent_unix_now(),
            bytes: script.len(),
        };
        write_meta(&dir, &recent);
        assert!(!auto_update_due(&dir));

        let old = BxMeta {
            version: "v1.0.0".to_string(),
            downloaded_at_unix: recent_unix_now().saturating_sub(AUTO_UPDATE_INTERVAL_SECS + 60),
            bytes: script.len(),
        };
        write_meta(&dir, &old);
        assert!(auto_update_due(&dir));

        // Metadata whose size does not match the script is treated as stale.
        write_meta(
            &dir,
            &BxMeta {
                version: "v2.0.0".to_string(),
                downloaded_at_unix: recent_unix_now(),
                bytes: script.len() + 1,
            },
        );
        assert!(auto_update_due(&dir));
        let _ = std::fs::remove_dir_all(&dir);

        // Missing metadata next to a valid script also triggers an update.
        let dir = temp_dir();
        write_valid_script(&dir);
        assert!(auto_update_due(&dir));
        let _ = std::fs::remove_dir_all(&dir);

        // Invalid script triggers an update even with fresh metadata.
        let dir = temp_dir();
        std::fs::write(dir.join(SCRIPT_FILENAME), "short").unwrap();
        write_meta(
            &dir,
            &BxMeta {
                version: "v2.0.0".to_string(),
                downloaded_at_unix: recent_unix_now(),
                bytes: 5,
            },
        );
        assert!(auto_update_due(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrapper_guards_execution_and_embeds_script() {
        let wrapped = wrap_better_xcloud_for_webview("console.log('bx');");
        assert!(wrapped.starts_with("(function () {"));
        assert!(wrapped.ends_with("})();\n"));
        assert!(wrapped.contains("window !== window.top"));
        assert!(wrapped.contains("config.portal_mode !== 'classic_better_xcloud'"));
        assert!(wrapped.contains("location.hostname !== 'www.xbox.com'"));
        assert!(wrapped.contains("/^\\/(?:[^/]+\\/)?play(?:\\/|$)/i"));
        assert!(wrapped.contains("/^\\/[^/]+\\/auth\\/msa(?:\\/|$)/i"));
        assert!(wrapped.contains("window.__THE_BOX_BX_ACTIVE__ = true;"));
        assert!(wrapped.contains("window.__THE_BOX_BX_ACTIVE__ = false;"));
        assert!(wrapped.contains("document.documentElement"));
        assert!(wrapped.contains("console.log('bx');"));
    }

    #[test]
    fn meta_roundtrips_through_json() {
        let meta = BxMeta {
            version: "v1.2.3".to_string(),
            downloaded_at_unix: 42,
            bytes: 1234,
        };
        let json = serde_json::to_string(&meta).unwrap();
        let restored: BxMeta = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, meta);
    }

    #[test]
    fn atomic_write_replaces_existing_file() {
        let dir = temp_dir();
        let path = dir.join("file.txt");
        std::fs::write(&path, "old").unwrap();
        write_atomic(&path, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert!(!tmp_path(&path).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn constants_match_upstream_locations() {
        assert!(RELEASE_API_URL.ends_with("/repos/redphx/better-xcloud/releases/latest"));
        assert!(DOWNLOAD_URL.ends_with("/better-xcloud.user.js"));
        assert_eq!(SCRIPT_FILENAME, "better-xcloud.user.js");
        assert_eq!(META_FILENAME, "better-xcloud.meta.json");
    }

    #[test]
    fn download_url_validation_allows_only_trusted_github_hosts() {
        assert!(is_trusted_download_url(DOWNLOAD_URL));
        assert!(is_trusted_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset/123"
        ));
        assert!(is_trusted_download_url(
            "https://release-assets.githubusercontent.com/123"
        ));
        assert!(!is_trusted_download_url(
            "http://github.com/redphx/better-xcloud"
        ));
        assert!(!is_trusted_download_url(
            "https://evil.com/better-xcloud.user.js"
        ));
        assert!(!is_trusted_download_url(
            "https://evil.com\\@github.com/better-xcloud.user.js"
        ));
    }
}
