//! Download, cache and inject the Better xCloud userscript (Linux / Rustls).

use crate::atomic_file::{tmp_path, write_atomic};
use crate::i18n::tr;
use crate::ipc::BxScriptStatus;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use ureq::config::Config;
use ureq::tls::{TlsConfig, TlsProvider};
use ureq::Agent;

pub const RELEASE_API_URL: &str =
    "https://api.github.com/repos/redphx/better-xcloud/releases/latest";
pub const DOWNLOAD_URL: &str =
    "https://github.com/redphx/better-xcloud/releases/latest/download/better-xcloud.user.js";
pub const SCRIPT_FILENAME: &str = "better-xcloud.user.js";
pub const META_FILENAME: &str = "better-xcloud.meta.json";

const USER_AGENT: &str = concat!("the-box/", env!("CARGO_PKG_VERSION"));
const REQUEST_TIMEOUT_SECS: u64 = 25;
const MAX_SCRIPT_BYTES: u64 = 8 * 1024 * 1024;
const MIN_SCRIPT_BYTES: usize = 10_000;
const AUTO_UPDATE_INTERVAL_SECS: u64 = 86_400;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BxMeta {
    pub version: String,
    pub downloaded_at_unix: u64,
    pub bytes: usize,
}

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

pub fn load_cached_script(scripts_dir: &Path) -> Option<String> {
    let script = std::fs::read_to_string(scripts_dir.join(SCRIPT_FILENAME)).ok()?;
    is_valid_script(&script).then_some(script)
}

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

    let now = unix_now();
    now.saturating_sub(meta.downloaded_at_unix) > AUTO_UPDATE_INTERVAL_SECS
}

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
                "Não foi possível serializar os metadados"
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

fn build_agent() -> Agent {
    let config = Config::builder()
        .timeout_global(Some(Duration::from_secs(REQUEST_TIMEOUT_SECS)))
        .tls_config(TlsConfig::builder().provider(TlsProvider::Rustls).build())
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
        .map_err(|err| err.to_string())?;

    let info: ReleaseInfo = response
        .body_mut()
        .read_json()
        .map_err(|err| err.to_string())?;

    let version = info
        .tag_name
        .filter(|tag| !tag.trim().is_empty())
        .unwrap_or_else(|| "latest".to_string());

    let asset_url = info
        .assets
        .unwrap_or_default()
        .into_iter()
        .find_map(|asset| {
            let name = asset.name?;
            let url = asset.browser_download_url?;
            if name.eq_ignore_ascii_case(SCRIPT_FILENAME) && is_trusted_download_url(&url) {
                Some(url)
            } else {
                None
            }
        })
        .unwrap_or_else(|| DOWNLOAD_URL.to_string());

    Ok((version, asset_url))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
