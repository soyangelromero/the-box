//! Native-only GitHub release updater. No web IPC can request installation.
use crate::i18n::tr;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const API: &str = "https://api.github.com/repos/soyangelromero/the-box/releases/latest";
const BASE: &str = "https://github.com/soyangelromero/the-box/releases/download";
const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    digest: Option<String>,
}

fn newer(release: &Release) -> Option<Version> {
    let version = Version::parse(release.tag_name.strip_prefix('v')?).ok()?;
    (!release.draft
        && !release.prerelease
        && version.pre.is_empty()
        && version.build.is_empty()
        && version > Version::parse(CURRENT).ok()?)
    .then_some(version)
}

fn sha256(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut result = String::from("sha256:");
    for byte in Sha256::digest(bytes) {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

fn verified(bytes: &[u8], digest: &str) -> bool {
    bytes.starts_with(b"MZ") && sha256(bytes) == digest
}

// Rename the running image without terminating it. Keep a versioned backup.
// Refuse to overwrite an existing backup or staging file.
fn install(exe: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let backup = exe.with_extension(format!("{CURRENT}.bak"));
    let stage = exe.with_extension("update");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stage)?;
    let written = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    let result = written.and_then(|_| {
        if backup.try_exists()? {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                tr(
                    "Ya existe una copia de esta versión",
                    "A backup of this version already exists",
                    "Já existe um backup desta versão",
                ),
            ));
        }
        fs::rename(exe, &backup)?;
        if let Err(error) = fs::rename(&stage, exe) {
            fs::rename(&backup, exe)?;
            return Err(error);
        }
        Ok(())
    });
    if result.is_err() {
        let _ = fs::remove_file(stage);
    }
    result
}

pub struct Download {
    pub version: Version,
    bytes: Vec<u8>,
}

pub fn download() -> Result<Option<Download>, String> {
    let agent = crate::bx_updater::build_agent();
    let mut response = agent
        .get(API)
        .header("User-Agent", concat!("the-box/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| e.to_string())?;
    let release: Release = response
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_json()
        .map_err(|e| e.to_string())?;
    let Some(version) = newer(&release) else {
        return Ok(None);
    };
    let digest = release
        .assets
        .iter()
        .find(|a| a.name == "the-box.exe")
        .and_then(|a| a.digest.as_deref())
        .ok_or(tr(
            "GitHub no proporcionó el SHA-256 del ejecutable",
            "GitHub did not provide the executable SHA-256 digest",
            "O GitHub não forneceu o SHA-256 do executável",
        ))?;
    let url = format!("{BASE}/v{version}/the-box.exe");
    let bytes = agent
        .get(&url)
        .header("User-Agent", "the-box")
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .with_config()
        .limit(32 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    if !verified(&bytes, digest) {
        return Err(tr(
            "El SHA-256 del ejecutable no coincide",
            "Executable SHA-256 mismatch",
            "O SHA-256 do executável não confere",
        )
        .into());
    }
    Ok(Some(Download { version, bytes }))
}

// Finish the rename on the event loop so that Quit cannot interrupt it.
pub fn finish(download: Download) -> Result<Version, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if exe.file_name().and_then(|s| s.to_str()) != Some("the-box.exe") {
        return Err(tr(
            "Se requiere el nombre the-box.exe para actualizar",
            "The executable must be named the-box.exe to update",
            "O executável precisa se chamar the-box.exe para atualizar",
        )
        .into());
    }
    install(&exe, &download.bytes).map_err(|e| e.to_string())?;
    Ok(download.version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_upgrades_only() {
        let mut release = Release {
            tag_name: "v99.0.0".into(),
            draft: false,
            prerelease: false,
            assets: vec![],
        };
        assert!(newer(&release).is_some());
        release.draft = true;
        assert!(newer(&release).is_none());
        release.draft = false;
        for tag in ["v0.1.4", "v99.1.0-rc.1", "../latest", "v99.1.0+dev"] {
            release.tag_name = tag.into();
            assert!(newer(&release).is_none());
        }
    }

    #[test]
    fn checks_digest_and_image() {
        let digest = sha256(b"MZtest");
        assert!(verified(b"MZtest", &digest));
        assert!(!verified(b"MZother", &digest));
        assert!(!verified(b"MZtest", ""));
    }

    #[test]
    fn backup_survives_repeat_install() {
        let dir = std::env::temp_dir().join(format!("the-box-install-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("the-box.exe");
        fs::write(&path, b"old").unwrap();
        let running = fs::File::open(&path).unwrap();
        install(&path, b"new").unwrap();
        assert!(install(&path, b"again").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(
            fs::read(path.with_extension(format!("{CURRENT}.bak"))).unwrap(),
            b"old"
        );
        drop(running);
        fs::remove_dir_all(dir).unwrap();
    }
}
