//! Sample data for looking at one screen without an account.
//!
//! `the-box --preview <page> [--ids file.json] [--video file.mp4]`
//!
//! Nothing here reads the saved session. Artwork comes from the public product
//! catalog, for the product ids of the given list.

use std::rc::Rc;
use std::thread;
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{gio, glib, Application};

use super::{ActiveTarget, AppState, UiMessage, APP_ID};
use crate::config::AppConfig;
use crate::media;
use crate::types::{
    AuthSession, ConnectStage, ConsoleInfo, DeviceCodePrompt, StreamFailure, StreamKind,
    StreamingRegion, TextRequest,
};
use crate::xbox_api::XboxApiClient;

struct Options {
    page: String,
    ids: Option<String>,
    video: Option<String>,
    /// Stand-in for the Xbox service, to rehearse a whole game.
    xbox: Option<String>,
    /// Rehearses it as a cloud game instead of the user's own console.
    cloud: bool,
}

fn parse(args: &[String]) -> Options {
    let value = |name: &str| {
        let index = args.iter().position(|arg| arg == name)?;
        args.get(index + 1).cloned()
    };
    Options {
        page: args.first().cloned().unwrap_or_else(|| "home".to_string()),
        ids: value("--ids"),
        video: value("--video"),
        xbox: value("--xbox"),
        cloud: args.iter().any(|arg| arg == "--cloud"),
    }
}

pub fn run(args: Vec<String>) -> i32 {
    // Before anything reads it, so the real session and settings stay out.
    std::env::set_var(
        "XDG_DATA_HOME",
        std::env::temp_dir().join("the-box-preview"),
    );
    crate::smooth::restore_choice();
    let options = Rc::new(parse(&args));
    let app = Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_activate(move |app| {
        let mut config = AppConfig::load();
        // With statistics shown, the measure would include drawing them.
        config.show_stats_hud = options.page == "hud";
        let state = super::build_app(app, config);
        if std::env::var_os("THE_BOX_PREVIEW_CPU_FRAMES").is_some() {
            media::disable_dmabuf();
        }
        open(&state, &options);
        state.window.present();
    });
    app.run_with_args::<&str>(&[]).into()
}

fn console(name: &str, id: &str, model: &str, power: &str) -> ConsoleInfo {
    ConsoleInfo {
        device_name: name.to_string(),
        server_id: id.to_string(),
        power_state: power.to_string(),
        console_type: model.to_string(),
        play_path: String::new(),
        out_of_home_warning: false,
        wireless_warning: false,
        is_dev_kit: false,
    }
}

fn open(state: &Rc<AppState>, options: &Options) {
    match options.page.as_str() {
        "login" => return state.show_page("login"),
        "device" => {
            state.show_page("login");
            state.login_view.show_prompt(&DeviceCodePrompt {
                user_code: "H7KQ2MXP".to_string(),
                device_code: String::new(),
                verification_uri: "https://www.microsoft.com/link".to_string(),
                interval: 5,
                expires_in: 900,
                message: String::new(),
            });
            return;
        }
        _ => {}
    }
    let session = AuthSession {
        gamertag: Some("Jugador Uno".to_string()),
        resolved_region: Some("BrazilSouth".to_string()),
        xhome_token: Some(String::new()),
        xhome_host: options.xbox.clone().unwrap_or_default(),
        xcloud_token: options.cloud.then(String::new),
        xcloud_host: options.xbox.clone(),
        xcloud_regions: ["EastUS", "SouthCentralUS", "WestUS", "BrazilSouth"]
            .map(|name| StreamingRegion {
                name: name.to_string(),
                base_uri: String::new(),
                is_default: false,
            })
            .into(),
        msal_lpt: Some(String::new()),
        ..AuthSession::default()
    };
    // A start with an account, slow enough to see what happens meanwhile.
    if options.page == "start" {
        let locale = state.config.borrow().sanitized_locale();
        match crate::catalog::load(&locale) {
            Some(titles) => state.show_saved_dashboard(titles),
            None => state.show_page("login"),
        }
        let generation = state.auth_coord.generation();
        let tx = state.ui_tx.clone();
        let fails = std::env::var_os("THE_BOX_PREVIEW_OFFLINE").is_some();
        thread::spawn(move || {
            thread::sleep(std::time::Duration::from_secs(4));
            let result = if fails {
                Err("Xbox Live authentication request failed".to_string())
            } else {
                Ok(Some(session))
            };
            tx.send(UiMessage::LoginRestore { generation, result });
        });
        return;
    }
    state.session.replace(Some(session));
    state.update_account_header();
    let consoles = vec![
        console("Sala", "sample-x", "XboxSeriesX", "On"),
        console("Dormitorio", "sample-s", "XboxSeriesS", "ConnectedStandby"),
        console("Xbox One", "sample-one", "XboxOneS", "Off"),
    ];
    if options.page != "empty" {
        state.set_cloud_loading(options.ids.is_some());
        state.ui_tx.send(UiMessage::Consoles {
            generation: 0,
            result: Ok(consoles.clone()),
        });
    }
    if let Some(path) = options.ids.clone() {
        let tx = state.ui_tx.clone();
        let locale = state.config.borrow().sanitized_locale();
        thread::spawn(move || {
            let ids: Vec<String> = std::fs::read(path)
                .ok()
                .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
                .and_then(|value| value.as_array().cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(|entry| entry.get("id")?.as_str().map(str::to_string))
                .collect();
            let client = XboxApiClient::new(String::new(), String::new(), locale.clone(), false);
            let titles = client.preview_titles(&ids);
            crate::catalog::save(&locale, &titles);
            tx.send(UiMessage::CloudTitles {
                generation: 0,
                result: Ok((titles, None)),
            });
        });
    }
    state.show_page(match options.page.as_str() {
        "library" => "cloud",
        "consoles" => "remote",
        _ => "home",
    });
    state.home_view.focus_start();

    let page = options.page.clone();
    let rehearsal = options.xbox.is_some();
    let cloud = options.cloud;
    let video = options.video.clone();
    let consoles = consoles.into_iter().next();
    let weak = Rc::downgrade(state);
    // Late enough for the row, its art and the descriptions to be in place.
    let delay = match page.as_str() {
        "game" | "connecting" => 6000,
        _ => 300,
    };
    glib::timeout_add_local_once(Duration::from_millis(delay), move || {
        let Some(state) = weak.upgrade() else {
            return;
        };
        match page.as_str() {
            "settings" | "settings-picture" | "settings-network" | "settings-voice"
            | "settings-system" => {
                state.open_settings();
                state.settings_view.show_category(match page.as_str() {
                    "settings-network" => 1,
                    "settings-picture" => 2,
                    "settings-voice" => 4,
                    "settings-system" => 5,
                    _ => 0,
                });
            }
            "text" => {
                let request = TextRequest {
                    title: "Escribe un mensaje".to_string(),
                    max_length: 250,
                    ..Default::default()
                };
                let choice = super::DictationChoice::from_config(&state.config.borrow());
                state.main_box.set_can_focus(false);
                state.text_box.open(request, choice);
            }
            "game" => state.home_view.select_for_preview(4),
            "connecting" => {
                state.show_page("player");
                state.backdrop.set_dim(super::LAUNCH_DIM);
                state
                    .player_view
                    .begin(StreamKind::Cloud, "Forza Horizon 5");
                state.player_view.progress(ConnectStage::Console);
            }
            "error" => {
                if let Some(console) = consoles {
                    state
                        .backdrop
                        .set_scene(super::home::console_scene(&console));
                }
                state.show_page("player");
                state.backdrop.set_dim(super::LAUNCH_DIM);
                state.player_view.begin(StreamKind::Home, "Sala");
                state.player_view.show_error(&StreamFailure {
                    stage: ConnectStage::Session,
                    code: "stream_start_failed",
                    detail: "HTTP 400".to_string(),
                    retryable: true,
                });
            }
            "play" | "hud" => {
                if rehearsal {
                    state.launch_target(ActiveTarget {
                        kind: if cloud {
                            StreamKind::Cloud
                        } else {
                            StreamKind::Home
                        },
                        target_id: "rehearsal".to_string(),
                        display_name: "Sala".to_string(),
                    });
                } else if let Some(video) = video {
                    state.launch_target(ActiveTarget {
                        kind: StreamKind::Home,
                        target_id: format!("file:{video}"),
                        display_name: "Sala".to_string(),
                    });
                }
            }
            _ => {}
        }
    });
}
