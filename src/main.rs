//! The Box — 100% Native Rust Xbox Cloud Gaming & Remote Play client.
//!
//! Uses GTK4, GStreamer WebRTC (with VA-API hardware decode), PipeWire audio,
//! and Linux evdev controllers directly — zero Chrome/Chromium/WebView required.

mod atomic_file;
mod config;
mod i18n;
mod regions;
mod sys_opt;
mod types;

mod auth;
mod call_sound;
mod catalog;
mod console_text;
mod gamepad;
mod h264;
mod media;
mod metrics;
mod packages;
mod protocol;
mod recents;
mod smooth;
mod speech;
mod stop;
mod ui;
mod voice;
mod xbox_api;

use std::env;
use std::io;
use std::process::Command;

fn print_help() {
    println!(
        "the-box [--check | --version | --help]\n\
         \n\
         100% native Rust Xbox Cloud Gaming & Remote Play client (zero Chrome).\n\
         Shortcuts: F9 / Ctrl+Shift+X (settings), Ctrl+F (search), F11 (fullscreen), Ctrl+Shift+S (HUD), Ctrl+Shift+M (microphone, can be changed), Esc (close; press twice to disconnect)\n\
         Runtime packages: {}",
        packages::install_command(&packages::ALL)
    );
}

fn run_check() {
    let plugins = media::check_runtime_plugins();
    let pads = gamepad::GamepadManager::new().connected_names();
    let inhibit_ok = Command::new("systemd-inhibit")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());

    println!("The Box {}", env!("CARGO_PKG_VERSION"));
    println!("Config:    {}", config::config_file_path().display());
    println!(
        "Tokens:    {} ({})",
        auth::tokens_file_path().display(),
        if auth::has_saved_tokens() {
            "saved"
        } else {
            "not signed in"
        }
    );
    println!(
        "GStreamer: {}",
        if plugins.gstreamer_version.is_empty() {
            "unknown"
        } else {
            plugins.gstreamer_version.as_str()
        }
    );
    println!(
        "WebRTC:    {}",
        if plugins.webrtcbin { "OK" } else { "MISSING" }
    );
    println!(
        "ICE:       {}",
        if plugins.ice_ok { "OK" } else { "MISSING" }
    );
    println!(
        "DTLS/SCTP: {}/{}",
        if plugins.dtls_ok { "OK" } else { "MISSING" },
        if plugins.sctp_ok { "OK" } else { "MISSING" }
    );
    println!(
        "H264 Parse:{}",
        if plugins.h264parse { " OK" } else { " MISSING" }
    );
    let decoders_detail = if plugins.available_decoders.is_empty() {
        String::new()
    } else {
        format!(" (available: {})", plugins.available_decoders.join(", "))
    };
    println!(
        "Decoder:   {}{decoders_detail}",
        plugins.video_decoder.as_deref().unwrap_or("MISSING")
    );
    println!(
        "VA Post:   {}",
        if plugins.vapostproc {
            "vapostproc"
        } else {
            "not installed"
        }
    );
    println!(
        "RTP H264:  {}",
        if plugins.rtph264depay {
            "OK"
        } else {
            "MISSING"
        }
    );
    println!(
        "RTP Opus:  {}",
        if plugins.rtpopusdepay {
            "OK"
        } else {
            "MISSING"
        }
    );
    println!(
        "Opus Dec:  {}",
        if plugins.opusdec { "OK" } else { "MISSING" }
    );
    println!(
        "Audio:     {}",
        plugins.audio_sink.as_deref().unwrap_or("MISSING")
    );
    println!(
        "Voice:     {}{}",
        voice::source_factory().unwrap_or("not available"),
        if voice::can_clean_up() {
            " (echo and noise removal)"
        } else {
            ""
        }
    );
    let microphones: Vec<String> = voice::list_microphones()
        .into_iter()
        .map(|microphone| microphone.name)
        .collect();
    println!(
        "Mics:      {}",
        if microphones.is_empty() {
            "none detected".to_string()
        } else {
            microphones.join(", ")
        }
    );
    println!(
        "Dictation: {}",
        if speech::model_state() == speech::ModelState::Ready {
            "ready"
        } else {
            "not downloaded"
        }
    );
    println!(
        "AppSink:   {}",
        if plugins.appsink { "OK" } else { "MISSING" }
    );
    println!(
        "Gamepads:  {}",
        if pads.is_empty() {
            "none detected".to_string()
        } else {
            pads.join(", ")
        }
    );
    println!(
        "Inhibit:   {}",
        if inhibit_ok {
            "systemd-inhibit"
        } else {
            "unavailable"
        }
    );

    if !plugins.missing_packages.is_empty() {
        println!(
            "Missing GStreamer runtime plugins: {}",
            packages::install_command(&plugins.missing_packages)
        );
    }
    if !matches!(
        plugins.video_decoder.as_deref(),
        Some("vah264dec" | "vaapih264dec")
    ) {
        println!(
            "Tip:       Hardware VA-API decoder (vah264dec) not found. For lower CPU & better video quality: {}",
            packages::install_command(&["gst-plugin-va"])
        );
    }
}

fn main() -> io::Result<()> {
    match env::args().nth(1).as_deref() {
        Some("--version") => {
            println!("The Box {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("--help" | "-h") => {
            print_help();
            return Ok(());
        }
        Some("--check") => {
            run_check();
            return Ok(());
        }
        // Only for The Box itself, which runs it to dictate.
        Some(speech::DICTATE_FLAG) => {
            let mut options = env::args().skip(2);
            let language = options.next().unwrap_or_default();
            let device = options.next().unwrap_or_default();
            std::process::exit(speech::run_dictation(&language, &device));
        }
        #[cfg(feature = "preview")]
        Some("--preview") => {
            i18n::activate(Default::default());
            std::process::exit(ui::run_preview(env::args().skip(2).collect()));
        }
        #[cfg(feature = "preview")]
        Some("--smooth-bench") => {
            let args: Vec<String> = env::args().skip(2).collect();
            return smooth::bench::run(&args).map_err(io::Error::other);
        }
        None => {}
        Some(other) => {
            return Err(io::Error::other(format!(
                "Unknown option '{other}'. See --help"
            )));
        }
    }

    let initial_config = config::AppConfig::load();
    i18n::activate(initial_config.ui_language);
    smooth::restore_choice();
    let priority = initial_config.process_priority;
    // Off this thread: opening the window does not have to wait for systemd.
    std::thread::spawn(move || {
        if let Err(err) = sys_opt::apply_process_priority(priority) {
            eprintln!("the-box: could not set the process priority: {err}");
        }
    });

    let exit_code = ui::run_app(initial_config);
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
    Ok(())
}
