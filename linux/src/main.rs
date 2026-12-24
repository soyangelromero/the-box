use std::{
    env, fs, io,
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::PathBuf,
    process::Command,
};

fn data_home() -> io::Result<PathBuf> {
    for (key, suffix) in [("XDG_DATA_HOME", ""), ("HOME", ".local/share")] {
        if let Some(root) = env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            return Ok(root.join(suffix).join("the-box/profile"));
        }
    }
    Err(io::Error::other(
        "Set HOME or XDG_DATA_HOME to an absolute directory",
    ))
}

fn main() -> io::Result<()> {
    let check = match env::args().nth(1).as_deref() {
        Some("--version") => {
            println!("The Box {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("--help") => {
            println!("the-box [--check | --version]   F9: settings");
            return Ok(());
        }
        Some("--check") => true,
        None => false,
        _ => return Err(io::Error::other("Unknown option. See --help")),
    };
    let ext = env::current_exe()?
        .with_file_name("extension")
        .canonicalize()?;
    if ext.as_os_str().as_encoded_bytes().contains(&b',') {
        return Err(io::Error::other(
            "Chromium requires an extension path without commas",
        ));
    }
    for file in [
        "manifest.json",
        "host.js",
        "i18n.js",
        "the_box_core.js",
        "overlay_ui.js",
    ] {
        fs::File::open(ext.join(file))?;
    }
    let profile = data_home()?;
    let mut browser = Command::new("chromium");
    if check {
        println!(
            "Profile: {}\nExtension: {}",
            profile.display(),
            ext.display()
        );
        if !browser.arg("--version").status()?.success() {
            return Err(io::Error::other("Check Chromium installation"));
        }
        return Ok(());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&profile)?;
    if env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
        browser.arg("--ozone-platform=wayland");
    }
    for (key, path) in [("--user-data-dir=", profile), ("--load-extension=", ext)] {
        let mut flag = std::ffi::OsString::from(key);
        flag.push(path);
        browser.arg(flag);
    }
    Err(browser
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--class=the-box",
            "--app=https://play.xbox.com/es-es",
        ])
        .exec())
}
