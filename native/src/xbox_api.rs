//! Xbox Cloud Gaming (xCloud) and Remote Play (xHome) REST/signaling API client.
//!
//! The public API in this module is consumed by the native streaming and UI
//! layers in Wave 2. Raw GS tokens are never included in error strings or
//! debug output.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

use crate::types::{ArtworkKind, CloudTitle, ConsoleInfo, StreamKind};

const CATALOG_PRODUCTS_URL: &str =
    "https://catalog.gamepass.com/v3/products?market=US&language={language}&hydration=RemoteLowJade0";
const CATALOG_DETAILS_URL: &str =
    "https://catalog.gamepass.com/v3/products?market=US&language={language}&hydration=RemoteHighSapphire0";
const MAX_CATALOG_PAGES: usize = 40;
const MAX_CATALOG_TITLES: usize = 4000;
/// About what fits in the first page of the library.
const CATALOG_FIRST_TITLES: usize = 48;
const CATALOG_PAGE_SIZE: usize = 50;
/// Public lists behind xbox.com/play, which take no account token: Game Pass
/// games, free games and games to stream if you own them.
const CLOUD_LIST_IDS: [&str; 3] = [
    "af206485-e87d-4624-9007-cb7f6d0cc42e",
    "51f14e5d-bdcb-4e04-b9cb-76e5057702df",
    "e4c1d680-2c70-45e4-a38d-8a292c68c700",
];
const CLOUD_LIST_URL: &str = "https://catalog.gamepass.com/sigls/v2?market=US&language=en-US&id=";
const CATALOG_HYDRATION_WORKERS: usize = 4;
const EXCLUDED_ARTWORK_PURPOSES: [&str; 7] = [
    "logo",
    "brand",
    "screenshot",
    "superheroart",
    "background",
    "hero",
    "featurepromotionalsquareart",
];

/// Polling exchange state for asynchronous GSSV signaling responses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exchange<T> {
    Pending,
    Ready(T),
}

/// Sanitized diagnostics describing a signaling HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeDiagnostics {
    pub status: u16,
    pub body_bytes: usize,
    pub shape: &'static str,
}

/// Response returned when a cloud or remote play session is created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartSessionResponse {
    pub session_path: String,
    /// Empty when Xbox leaves it out, as `/state` tells it anyway.
    pub state: String,
}

/// Current state of a streaming session.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct SessionStateResponse {
    #[serde(default)]
    pub state: Option<String>,
    #[serde(rename = "errorDetails", default)]
    pub error_details: Option<serde_json::Value>,
    /// Server that took the session over, already checked and in use.
    #[serde(rename = "transferUri", default)]
    pub transfer_uri: Option<String>,
}

/// A single ICE candidate exchanged with the GSSV signaling endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct IceCandidatePayload {
    pub candidate: String,
    #[serde(rename = "sdpMid", default)]
    pub sdp_mid: Option<String>,
    #[serde(
        rename = "sdpMLineIndex",
        default,
        deserialize_with = "deserialize_optional_u32"
    )]
    pub sdp_m_line_index: Option<u32>,
}

fn deserialize_optional_u32<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(num)) => num
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| serde::de::Error::custom("invalid sdpMLineIndex number")),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed
                    .parse::<u32>()
                    .map(Some)
                    .map_err(serde::de::Error::custom)
            }
        }
        Some(_) => Err(serde::de::Error::custom(
            "expected integer or string for sdpMLineIndex",
        )),
    }
}

/// REST/signaling client for a single GSSV offering token.
#[derive(Clone)]
pub struct XboxApiClient {
    agent: ureq::Agent,
    base_host: String,
    gs_token: String,
    locale: String,
    force_1080p: bool,
    bypass_ip: Option<String>,
    /// Where the current session lives, once Xbox moved it.
    session_host: Arc<Mutex<Option<String>>>,
}

impl fmt::Debug for XboxApiClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XboxApiClient")
            .field("base_host", &self.base_host)
            .field("locale", &self.locale)
            .field("force_1080p", &self.force_1080p)
            .field("bypass_ip", &self.bypass_ip)
            .field("gs_token", &"<redacted>")
            .finish()
    }
}

/// OS the client claims to be; Xbox picks the stream resolution from it.
fn os_name(force_1080p: bool) -> &'static str {
    if force_1080p {
        "windows"
    } else {
        "android"
    }
}

fn build_device_info_header(force_1080p: bool) -> String {
    let os_name = os_name(force_1080p);
    json!({
        "appInfo": {
            "env": {
                "clientAppId": "www.xbox.com",
                "clientAppType": "browser",
                "clientAppVersion": "21.1.98",
                "clientSdkVersion": "8.5.3",
                "httpEnvironment": "prod",
                "sdkInstallId": ""
            }
        },
        "dev": {
            "hw": {
                "make": "Microsoft",
                "model": "unknown",
                "sdktype": "web"
            },
            "os": {
                "name": os_name,
                "ver": "22631.2715",
                "platform": "desktop"
            },
            "displayInfo": {
                "dimensions": {
                    "widthInPixels": 1920,
                    "heightInPixels": 1080
                },
                "pixelDensity": {
                    "dpiX": 2,
                    "dpiY": 2
                }
            },
            "browser": {
                "browserName": "chrome",
                "browserVersion": "131.0"
            }
        }
    })
    .to_string()
}

/// Origin of an address Xbox handed over. The account token follows it, so
/// anything outside Xbox Live is refused.
fn xbox_origin(address: &str) -> Option<String> {
    let url = Url::parse(address.trim()).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let trusted = url.scheme() == "https" && host.ends_with(".xboxlive.com");
    trusted.then(|| url.origin().ascii_serialization())
}

/// Only the session's address is needed to go on; the rest varies with the kind
/// of account and game. The error says what came instead, without any value.
fn parse_start_session(raw: &str, kind: &str) -> Result<StartSessionResponse, String> {
    if raw.trim().is_empty() {
        return Err("empty answer".to_string());
    }
    let value: Value =
        serde_json::from_str(raw).map_err(|_| "the answer is not JSON".to_string())?;
    let text = |key: &str| {
        find_field(&value, key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    let session_path = text("sessionPath")
        .map(str::to_string)
        .or_else(|| text("sessionId").map(|id| format!("v5/sessions/{kind}/{id}")));
    if let Some(session_path) = session_path {
        return Ok(StartSessionResponse {
            session_path,
            state: text("state").unwrap_or_default().to_string(),
        });
    }
    if let Some(code) = extract_safe_error_code(&value) {
        return Err(code);
    }
    let fields: Vec<&str> = value
        .as_object()
        .into_iter()
        .flat_map(|object| object.keys())
        .map(String::as_str)
        .filter(|key| is_safe_error_code(key))
        .take(16)
        .collect();
    Err(format!(
        "no session in the answer, only [{}]",
        fields.join(" ")
    ))
}

fn normalize_session_path(session_path: &str) -> String {
    session_path.trim().trim_matches('/').to_string()
}

fn normalize_image_url(url: &str) -> String {
    let trimmed = url.trim();
    match trimmed.strip_prefix("//") {
        Some(rest) => format!("https://{rest}"),
        None => trimmed.to_string(),
    }
}

fn optimize_store_image_url(raw: &str, kind: ArtworkKind) -> String {
    let normalized = normalize_image_url(raw);
    let Ok(mut parsed) = Url::parse(&normalized) else {
        return normalized;
    };
    let Some(host) = parsed.host_str() else {
        return normalized;
    };
    if !host.eq_ignore_ascii_case("store-images.s-microsoft.com") {
        return normalized;
    }
    let signed = parsed.query_pairs().any(|(key, _)| {
        matches!(
            key.to_ascii_lowercase().as_str(),
            "sig" | "signature" | "sv" | "se" | "sp" | "st"
        )
    });
    if signed {
        return normalized;
    }
    let preserved: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(key, _)| !matches!(key.to_ascii_lowercase().as_str(), "w" | "h" | "q" | "mode"))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    parsed.set_query(None);
    {
        let mut pairs = parsed.query_pairs_mut();
        for (key, value) in preserved {
            pairs.append_pair(&key, &value);
        }
        pairs.append_pair("w", "300");
        match kind {
            ArtworkKind::Poster => {
                pairs.append_pair("h", "450");
                pairs.append_pair("q", "85");
                pairs.append_pair("mode", "crop");
            }
            ArtworkKind::Tile => {
                pairs.append_pair("h", "300");
                pairs.append_pair("q", "85");
                pairs.append_pair("mode", "scale");
            }
            ArtworkKind::Unknown => {
                pairs.append_pair("q", "85");
                pairs.append_pair("mode", "scale");
            }
        }
    }
    parsed.to_string()
}

/// Editorial data for one game, fetched only when it is on screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TitleDetails {
    pub studio: String,
    pub category: String,
    pub description: String,
    pub hero_url: Option<String>,
}

/// Size of the full-window artwork: enough for 1080p without wasting memory.
fn hero_image_url(raw: &str) -> String {
    let url = normalize_image_url(raw);
    match Url::parse(&url) {
        Ok(mut parsed)
            if parsed.host_str() == Some("store-images.s-microsoft.com")
                && parsed.query().is_none() =>
        {
            parsed.set_query(Some("w=1600&h=900&q=80&mode=scale"));
            parsed.to_string()
        }
        _ => url,
    }
}

fn single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_title_details(value: &Value, product_id: &str) -> Option<TitleDetails> {
    let products = find_field(value, "Products")?.as_object()?;
    let product = products
        .iter()
        .find(|(id, _)| id.eq_ignore_ascii_case(product_id))
        .map(|(_, product)| product)?;
    let text = |key: &str| value_str(product, key).map(|text| single_line(&text));
    let non_empty = |keys: [&str; 2]| {
        keys.into_iter()
            .filter_map(text)
            .find(|text| !text.is_empty())
            .unwrap_or_default()
    };
    // Some games credit half a dozen studios, "A | B | C": the first leads.
    let studios = non_empty(["DeveloperName", "PublisherName"]);
    let studio = studios.split('|').next().unwrap_or_default().trim();
    Some(TitleDetails {
        studio: studio.to_string(),
        category: find_field(product, "LocalizedCategories")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(Value::as_str)
            .map(single_line)
            .unwrap_or_default(),
        description: non_empty(["ProductDescriptionShort", "ProductDescription"]),
        hero_url: ["Image_Hero", "Image_SuperHeroArt"]
            .into_iter()
            .filter_map(|key| find_field(product, key))
            .find_map(image_object_url)
            .map(|url| hero_image_url(&url)),
    })
}

fn find_field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let object = value.as_object()?;
    if let Some(found) = object.get(key) {
        return Some(found);
    }
    object
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
        .map(|(_, found)| found)
}

fn value_str(value: &Value, key: &str) -> Option<String> {
    find_field(value, key)
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn value_bool(value: &Value, key: &str) -> Option<bool> {
    find_field(value, key).and_then(Value::as_bool)
}

fn response_items<'a>(value: &'a Value, keys: &[&str]) -> &'a [Value] {
    for key in keys {
        if let Some(items) = value.get(*key).and_then(Value::as_array) {
            return items;
        }
    }
    value.as_array().map_or(&[], Vec::as_slice)
}

fn extract_error_detail(raw: &str) -> Option<String> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let detail = value
        .get("message")
        .or_else(|| value.get("errorMessage"))
        .or_else(|| value.get("error"))
        .or_else(|| value.pointer("/error/message"))
        .or_else(|| value.pointer("/errorDetails/message"))
        .and_then(Value::as_str)
        .filter(|detail| !detail.is_empty())?;
    Some(detail.chars().take(200).collect())
}

fn api_error(context: &str, status: u16, raw: &str) -> String {
    match extract_error_detail(raw) {
        Some(detail) => format!("{context} failed (HTTP {status}): {detail}"),
        None => format!("{context} failed with HTTP {status}"),
    }
}

fn read_response(
    mut response: ureq::http::Response<ureq::Body>,
    context: &str,
) -> Result<(u16, String), String> {
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("Failed to read {context} response: {err}"))?;
    Ok((status, body))
}

fn parse_console(item: &Value) -> Option<ConsoleInfo> {
    let server_id = value_str(item, "serverId")?;
    if server_id.is_empty() {
        return None;
    }
    Some(ConsoleInfo {
        device_name: value_str(item, "deviceName").unwrap_or_default(),
        server_id,
        power_state: value_str(item, "powerState").unwrap_or_default(),
        console_type: value_str(item, "consoleType").unwrap_or_default(),
        play_path: value_str(item, "playPath").unwrap_or_default(),
        out_of_home_warning: value_bool(item, "outOfHomeWarning").unwrap_or(false),
        wireless_warning: value_bool(item, "wirelessWarning").unwrap_or(false),
        is_dev_kit: value_bool(item, "isDevKit").unwrap_or(false),
    })
}

fn parse_cloud_title(item: &Value) -> Option<CloudTitle> {
    let title_id = value_str(item, "titleId")?;
    if title_id.is_empty() {
        return None;
    }
    let details = find_field(item, "details");
    let product_id = details
        .and_then(|details| value_str(details, "productId"))
        .or_else(|| value_str(item, "productId"))
        .unwrap_or_default();
    let flag = |key: &str| {
        details
            .and_then(|details| value_bool(details, key))
            .or_else(|| value_bool(item, key))
            .unwrap_or(false)
    };
    // Free games such as Fortnite need nothing in the account.
    let has_entitlement = flag("hasEntitlement") || flag("isFreeInStore");
    let name = details
        .and_then(|details| value_str(details, "name"))
        .or_else(|| value_str(item, "name"))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| title_id.clone());
    Some(CloudTitle {
        title_id,
        product_id,
        name,
        box_art_url: None,
        artwork_kind: ArtworkKind::Unknown,
        alternate_art_url: None,
        has_entitlement,
        game_pass: None,
    })
}

#[derive(Debug)]
struct CatalogMetadata {
    name: String,
    box_art_url: Option<String>,
    artwork_kind: ArtworkKind,
    alternate_art_url: Option<String>,
    game_pass: Option<bool>,
}

fn image_object_url(value: &Value) -> Option<String> {
    if let Some(url) = value.as_str() {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
        return None;
    }
    for key in ["URL", "Uri", "ImageUrl", "Url"] {
        if let Some(url) = value_str(value, key) {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn artwork_object_purpose(value: &Value) -> String {
    value_str(value, "ImagePurpose")
        .or_else(|| value_str(value, "Purpose"))
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn is_excluded_artwork_purpose(purpose: &str) -> bool {
    EXCLUDED_ARTWORK_PURPOSES
        .iter()
        .any(|excluded| purpose.contains(excluded))
}

fn json_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn collect_artwork_candidates(source: &Value, out: &mut Vec<(u8, ArtworkKind, String)>) {
    if !source.is_object() {
        return;
    }
    if let Some(poster) = find_field(source, "Image_Poster") {
        let purpose = artwork_object_purpose(poster);
        if !is_excluded_artwork_purpose(&purpose) {
            if let Some(url) = image_object_url(poster) {
                out.push((1, ArtworkKind::Poster, url));
            }
        }
    }
    if let Some(images) = find_field(source, "Images").and_then(Value::as_array) {
        for image in images {
            let Some(url) = image_object_url(image) else {
                continue;
            };
            let purpose = artwork_object_purpose(image);
            if is_excluded_artwork_purpose(&purpose) {
                continue;
            }
            if purpose.contains("poster") || purpose.contains("boxart") {
                out.push((2, ArtworkKind::Poster, url));
                continue;
            }
            if let (Some(width), Some(height)) = (
                find_field(image, "Width").and_then(json_number),
                find_field(image, "Height").and_then(json_number),
            ) {
                if width > 0.0 && height > 0.0 {
                    let ratio = width / height;
                    if height > width && (0.55..=0.80).contains(&ratio) {
                        out.push((3, ArtworkKind::Poster, url));
                        continue;
                    }
                    if (0.85..=1.18).contains(&ratio) {
                        out.push((5, ArtworkKind::Tile, url));
                        continue;
                    }
                }
            }
        }
    }
    if let Some(tile) = find_field(source, "Image_Tile") {
        let purpose = artwork_object_purpose(tile);
        if !is_excluded_artwork_purpose(&purpose) {
            if let Some(url) = image_object_url(tile) {
                out.push((4, ArtworkKind::Tile, url));
            }
        }
    }
    for key in ["ImageUrl", "Uri"] {
        if let Some(url) = value_str(source, key) {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                out.push((6, ArtworkKind::Unknown, trimmed.to_string()));
                break;
            }
        }
    }
}

fn extract_artwork(
    product: &Value,
    localized: Option<&Value>,
) -> (Option<String>, ArtworkKind, Option<String>) {
    let mut raw = Vec::new();
    collect_artwork_candidates(product, &mut raw);
    if let Some(localized) = localized {
        collect_artwork_candidates(localized, &mut raw);
    }
    raw.sort_by_key(|(rank, _, _)| *rank);
    let mut seen = HashSet::new();
    let mut selected: Vec<(ArtworkKind, String)> = Vec::new();
    for (_rank, kind, url) in raw {
        let key = normalize_image_url(&url);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        selected.push((kind, url));
        if selected.len() >= 2 {
            break;
        }
    }
    let primary = selected
        .first()
        .map(|(kind, url)| optimize_store_image_url(url, *kind));
    let primary_kind = selected
        .first()
        .map(|(kind, _)| *kind)
        .unwrap_or(ArtworkKind::Unknown);
    let alternate = selected
        .get(1)
        .map(|(kind, url)| optimize_store_image_url(url, *kind));
    (primary, primary_kind, alternate)
}

fn collect_strings_bounded(value: &Value, depth: u8, out: &mut Vec<String>) {
    if depth > 4 {
        return;
    }
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => {
            for item in items {
                collect_strings_bounded(item, depth + 1, out);
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                out.push(key.clone());
                collect_strings_bounded(item, depth + 1, out);
            }
        }
        _ => {}
    }
}

fn extract_game_pass_flag(product: &Value) -> Option<bool> {
    let mut found_metadata = false;
    let mut strings = Vec::new();
    for key in ["XCloudOfferings", "Programs"] {
        if let Some(field) = find_field(product, key) {
            if !field.is_null() {
                found_metadata = true;
                collect_strings_bounded(field, 0, &mut strings);
            }
        }
    }
    if !found_metadata {
        return None;
    }
    let is_game_pass = strings.iter().any(|value| {
        let upper = value.to_ascii_uppercase();
        upper.contains("GPULTIMATE")
            || upper.contains("GAMEPASS")
            || upper.contains("XGPU")
            || upper == "GP"
    });
    Some(is_game_pass)
}

fn catalog_metadata_from_product(product: &Value) -> Option<CatalogMetadata> {
    if !product.is_object() {
        return None;
    }
    let localized = find_field(product, "LocalizedProperties")
        .and_then(Value::as_array)
        .and_then(|items| items.first());
    let name = value_str(product, "ProductTitle")
        .filter(|name| !name.is_empty())
        .or_else(|| {
            localized.and_then(|props| {
                value_str(props, "ProductTitle").or_else(|| value_str(props, "Title"))
            })
        })
        .or_else(|| value_str(product, "Title").filter(|name| !name.is_empty()))
        .unwrap_or_default();
    let (box_art_url, artwork_kind, alternate_art_url) = extract_artwork(product, localized);
    let game_pass = extract_game_pass_flag(product);
    if name.is_empty() && box_art_url.is_none() && game_pass.is_none() {
        return None;
    }
    Some(CatalogMetadata {
        name,
        box_art_url,
        artwork_kind,
        alternate_art_url,
        game_pass,
    })
}

fn parse_catalog_product_entry(product: &Value) -> Option<(String, CatalogMetadata)> {
    let product_id = value_str(product, "ProductId")
        .or_else(|| value_str(product, "StoreId"))
        .filter(|id| !id.is_empty())?;
    let metadata = catalog_metadata_from_product(product)?;
    Some((product_id, metadata))
}

fn parse_catalog_products(value: &Value) -> HashMap<String, CatalogMetadata> {
    let mut result = HashMap::new();
    let Some(products) = find_field(value, "Products") else {
        return result;
    };
    if let Some(map) = products.as_object() {
        for (product_id, product) in map {
            if let Some(metadata) = catalog_metadata_from_product(product) {
                result.insert(product_id.to_ascii_uppercase(), metadata);
            }
        }
    } else if let Some(array) = products.as_array() {
        for product in array {
            if let Some((product_id, metadata)) = parse_catalog_product_entry(product) {
                result.insert(product_id.to_ascii_uppercase(), metadata);
            }
        }
    }
    result
}

fn apply_catalog_metadata(title: &mut CloudTitle, entry: &CatalogMetadata, overwrite: bool) {
    if !entry.name.is_empty() && (overwrite || title.name == title.title_id) {
        title.name = entry.name.clone();
    }
    if entry.box_art_url.is_some() && (overwrite || title.box_art_url.is_none()) {
        title.box_art_url = entry.box_art_url.clone();
        title.artwork_kind = entry.artwork_kind;
        title.alternate_art_url = entry.alternate_art_url.clone();
    }
    if entry.game_pass.is_some() && (overwrite || title.game_pass.is_none()) {
        title.game_pass = entry.game_pass;
    }
}

/// Product ids of a public list, whose first entry describes the list.
fn parse_cloud_list(value: &Value) -> Vec<String> {
    let items = value.as_array().map(Vec::as_slice).unwrap_or_default();
    items
        .iter()
        .filter_map(|item| value_str(item, "id"))
        .map(|id| id.trim().to_ascii_uppercase())
        .filter(|id| !id.is_empty())
        .collect()
}

/// Listed products that the account's own catalog did not bring.
fn missing_products(titles: &[CloudTitle], listed: Vec<String>) -> Vec<String> {
    let mut known: HashSet<String> = titles
        .iter()
        .map(|title| title.product_id.to_ascii_uppercase())
        .collect();
    listed
        .into_iter()
        .filter(|id| known.insert(id.clone()))
        .collect()
}

/// Adds what the account can play and was not there yet.
fn add_playable_titles(titles: &mut Vec<CloudTitle>, found: Vec<CloudTitle>) {
    let mut known: HashSet<String> = titles.iter().map(|title| title.title_id.clone()).collect();
    for title in found {
        if titles.len() >= MAX_CATALOG_TITLES {
            return;
        }
        if title.has_entitlement && known.insert(title.title_id.clone()) {
            titles.push(title);
        }
    }
}

struct CatalogPage {
    titles: Vec<CloudTitle>,
    continuation_token: Option<String>,
    continuation_uri: Option<String>,
}

fn parse_cloud_titles_page(raw: &str) -> Result<CatalogPage, String> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|_| "List cloud titles response was not valid JSON".to_string())?;
    let items = response_items(&value, &["results", "titles"]);
    let titles = items.iter().filter_map(parse_cloud_title).collect();
    let continuation_token = value_str(&value, "continuationToken")
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty());
    let continuation_uri = value_str(&value, "continuationUri")
        .map(|uri| uri.trim().to_string())
        .filter(|uri| !uri.is_empty());
    Ok(CatalogPage {
        titles,
        continuation_token,
        continuation_uri,
    })
}

fn urls_same_origin(left: &Url, right: &Url) -> bool {
    left.scheme().eq_ignore_ascii_case(right.scheme())
        && left
            .host_str()
            .map(str::to_ascii_lowercase)
            .eq(&right.host_str().map(str::to_ascii_lowercase))
        && left.port_or_known_default() == right.port_or_known_default()
}

fn build_next_catalog_url(
    base: &Url,
    origin: &Url,
    continuation_token: Option<&str>,
    continuation_uri: Option<&str>,
) -> Option<String> {
    if let Some(token) = continuation_token {
        let mut next = base.clone();
        let existing: Vec<(String, String)> = next
            .query_pairs()
            .filter(|(key, _)| !key.eq_ignore_ascii_case("continuationToken"))
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        next.set_query(None);
        {
            let mut pairs = next.query_pairs_mut();
            for (key, value) in existing {
                pairs.append_pair(&key, &value);
            }
            pairs.append_pair("continuationToken", token);
        }
        return Some(next.to_string());
    }
    let uri = continuation_uri?;
    let resolved = origin.join(uri).ok()?;
    if !urls_same_origin(&resolved, origin) {
        return None;
    }
    Some(resolved.to_string())
}

struct CatalogPagination {
    base: Url,
    origin: Url,
    next_url: String,
    visited: HashSet<String>,
    seen_title_ids: HashSet<String>,
    titles: Vec<CloudTitle>,
    pages: usize,
    /// Set when a ceiling stopped pagination while more results were available.
    truncated: bool,
}

impl CatalogPagination {
    fn new(first_url: &str, origin_url: &str) -> Result<Self, String> {
        let base =
            Url::parse(first_url).map_err(|_| "Invalid cloud titles endpoint".to_string())?;
        let origin =
            Url::parse(origin_url).map_err(|_| "Invalid cloud titles endpoint".to_string())?;
        Ok(Self {
            base,
            origin,
            next_url: first_url.to_string(),
            visited: HashSet::new(),
            seen_title_ids: HashSet::new(),
            titles: Vec::new(),
            pages: 0,
            truncated: false,
        })
    }

    fn next_page_url(&mut self) -> Option<String> {
        if self.pages >= MAX_CATALOG_PAGES || self.titles.len() >= MAX_CATALOG_TITLES {
            return None;
        }
        let url = self.next_url.clone();
        if url.is_empty() || !self.visited.insert(url.clone()) {
            return None;
        }
        Some(url)
    }

    fn apply_page(&mut self, page: CatalogPage) -> Option<String> {
        self.pages = self.pages.saturating_add(1);
        for title in page.titles {
            if self.titles.len() >= MAX_CATALOG_TITLES {
                self.truncated = true;
                break;
            }
            if self.seen_title_ids.insert(title.title_id.clone()) {
                self.titles.push(title);
            }
        }
        if self.pages >= MAX_CATALOG_PAGES || self.titles.len() >= MAX_CATALOG_TITLES {
            if page.continuation_token.is_some() || page.continuation_uri.is_some() {
                self.truncated = true;
            }
            self.next_url.clear();
            return None;
        }
        let next = build_next_catalog_url(
            &self.base,
            &self.origin,
            page.continuation_token.as_deref(),
            page.continuation_uri.as_deref(),
        )?;
        if self.visited.contains(&next) {
            return None;
        }
        self.next_url = next.clone();
        Some(next)
    }
}

/// Decodes a Teredo IPv6 address into `(client_ipv4, server_ipv4, udp_port)`.
fn decode_teredo_addr(address: Ipv6Addr) -> Option<(Ipv4Addr, Ipv4Addr, u16)> {
    let segments = address.segments();
    if segments[0] != 0x2001 || segments[1] != 0x0000 {
        return None;
    }
    let server_ip = Ipv4Addr::from((u32::from(segments[2]) << 16) | u32::from(segments[3]));
    let obfuscated_ip = (u32::from(segments[6]) << 16) | u32::from(segments[7]);
    let client_ip = Ipv4Addr::from(!obfuscated_ip);
    let port = !segments[5];
    Some((client_ip, server_ip, port))
}

fn decode_teredo(ip: &str) -> Option<(Ipv4Addr, Ipv4Addr, u16)> {
    let address: Ipv6Addr = ip.trim().parse().ok()?;
    decode_teredo_addr(address)
}

fn strip_candidate_prefix(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let body = trimmed.strip_prefix("a=").unwrap_or(trimmed);
    let lower = body.to_ascii_lowercase();
    if !lower.starts_with("candidate:") {
        return None;
    }
    Some(body)
}

fn parse_candidate_ip(token: &str) -> Option<IpAddr> {
    let trimmed = token.trim().trim_start_matches('[').trim_end_matches(']');
    trimmed.parse::<IpAddr>().ok()
}

struct ValidatedCandidate {
    transport_upper: String,
    ip: IpAddr,
    port: u16,
}

fn validate_ice_candidate(raw: &str) -> Option<ValidatedCandidate> {
    let body = strip_candidate_prefix(raw)?;
    let tokens: Vec<&str> = body.split_whitespace().collect();
    if tokens.len() < 6 {
        return None;
    }
    let transport_upper = tokens[2].to_ascii_uppercase();
    if transport_upper == "UDP"
        && tokens
            .iter()
            .any(|token| token.eq_ignore_ascii_case("tcptype"))
    {
        return None;
    }
    let ip = parse_candidate_ip(tokens[4])?;
    if ip.is_unspecified() {
        return None;
    }
    let port = tokens[5].parse::<u16>().ok()?;
    if port == 0 {
        return None;
    }
    Some(ValidatedCandidate {
        transport_upper,
        ip,
        port,
    })
}

fn candidate_ip_family(raw: &str) -> Option<bool> {
    let body = strip_candidate_prefix(raw)?;
    let ip_token = body.split_whitespace().nth(4)?;
    let ip = parse_candidate_ip(ip_token)?;
    Some(ip.is_ipv6())
}

fn stable_sort_candidates_by_preference(candidates: &mut [IceCandidatePayload], prefer_ipv6: bool) {
    candidates.sort_by_key(
        |candidate| match candidate_ip_family(&candidate.candidate) {
            Some(true) => {
                if prefer_ipv6 {
                    0u8
                } else {
                    1u8
                }
            }
            Some(false) => {
                if prefer_ipv6 {
                    1u8
                } else {
                    0u8
                }
            }
            None => 2u8,
        },
    );
}

/// Validates and prepares remote ICE candidates for the given stream kind.
///
/// Synthetic Teredo IPv4 host expansion is restricted to Remote Play
/// (`StreamKind::Home`). Candidates are deduplicated globally by
/// `(transport, ip, port)`, native IPv6 candidates are preserved, and the
/// result is stable-sorted by address family preference.
pub fn prepare_remote_candidates(
    candidates: Vec<IceCandidatePayload>,
    kind: StreamKind,
    prefer_ipv6: bool,
) -> Vec<IceCandidatePayload> {
    let mut result: Vec<IceCandidatePayload> = Vec::new();
    let mut seen: HashSet<(String, IpAddr, u16)> = HashSet::new();
    let mut next_foundation: u32 = 10;
    for candidate in candidates {
        let Some(validated) = validate_ice_candidate(&candidate.candidate) else {
            continue;
        };
        let original_key = (
            validated.transport_upper.clone(),
            validated.ip,
            validated.port,
        );
        if !seen.insert(original_key) {
            continue;
        }
        let teredo = match validated.ip {
            IpAddr::V6(address) => decode_teredo_addr(address),
            IpAddr::V4(_) => None,
        };
        result.push(candidate.clone());
        if !matches!(kind, StreamKind::Home) {
            continue;
        }
        let Some((client_ip, server_ip, udp_port)) = teredo else {
            continue;
        };
        let candidate_port = validated.port;
        let mut local_seen: Vec<(Ipv4Addr, u16)> = Vec::new();
        for (address, port) in [
            (client_ip, udp_port),
            (client_ip, 9002),
            (server_ip, candidate_port),
            (client_ip, candidate_port),
            (server_ip, 3074),
            (client_ip, 3074),
        ] {
            if port == 0 || address.is_unspecified() {
                continue;
            }
            if local_seen.contains(&(address, port)) {
                continue;
            }
            local_seen.push((address, port));
            let ip_addr = IpAddr::V4(address);
            let synthetic_key = ("UDP".to_string(), ip_addr, port);
            if !seen.insert(synthetic_key) {
                continue;
            }
            let foundation = next_foundation;
            next_foundation = next_foundation.saturating_add(1);
            result.push(IceCandidatePayload {
                candidate: format!("a=candidate:{foundation} 1 UDP 100 {address} {port} typ host "),
                sdp_mid: candidate.sdp_mid.clone(),
                sdp_m_line_index: candidate.sdp_m_line_index,
            });
        }
    }
    stable_sort_candidates_by_preference(&mut result, prefer_ipv6);
    result
}

/// Stable-sorts local ICE candidates by IPv4/IPv6 preference.
pub fn order_local_candidates(
    candidates: Vec<IceCandidatePayload>,
    prefer_ipv6: bool,
) -> Vec<IceCandidatePayload> {
    let mut ordered = candidates;
    stable_sort_candidates_by_preference(&mut ordered, prefer_ipv6);
    ordered
}

fn exchange_diag(status: u16, body_bytes: usize, shape: &'static str) -> ExchangeDiagnostics {
    ExchangeDiagnostics {
        status,
        body_bytes,
        shape,
    }
}

fn value_has_error_content(candidate: &Value, depth: u8) -> bool {
    if depth > 3 {
        return false;
    }
    match candidate {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::String(text) => !text.trim().is_empty(),
        Value::Number(num) => num.as_i64() != Some(0) && num.as_u64() != Some(0),
        Value::Array(items) => items
            .iter()
            .any(|item| value_has_error_content(item, depth + 1)),
        Value::Object(map) => map
            .values()
            .any(|val| value_has_error_content(val, depth + 1)),
    }
}

pub(crate) fn is_safe_error_code(raw: &str) -> bool {
    let len = raw.len();
    (1..=48).contains(&len)
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn safe_error_code_from(candidate: &Value) -> Option<String> {
    match candidate {
        Value::String(raw) => {
            let trimmed = raw.trim();
            is_safe_error_code(trimmed).then(|| trimmed.to_string())
        }
        Value::Number(number) => number
            .as_u64()
            .map(|code| code.to_string())
            .or_else(|| number.as_i64().map(|code| code.to_string()))
            .filter(|code| code != "0" && is_safe_error_code(code)),
        _ => None,
    }
}

/// Error code of a session state response. The server message is never exposed.
pub fn session_error_code(response: &SessionStateResponse) -> Option<String> {
    response
        .error_details
        .as_ref()
        .and_then(|details| find_field(details, "code"))
        .and_then(safe_error_code_from)
}

fn extract_safe_error_code_at(value: &Value, depth: u8) -> Option<String> {
    let direct = [
        find_field(value, "errorDetails").and_then(|details| find_field(details, "code")),
        find_field(value, "code"),
    ];
    if let Some(code) = direct.into_iter().flatten().find_map(safe_error_code_from) {
        return Some(code);
    }
    if depth < 2 {
        let nested = match find_field(value, "exchangeResponse") {
            Some(Value::String(text)) => serde_json::from_str::<Value>(text.trim())
                .ok()
                .and_then(|inner| extract_safe_error_code_at(&inner, depth + 1)),
            Some(inner @ Value::Object(_)) => extract_safe_error_code_at(inner, depth + 1),
            _ => None,
        };
        if nested.is_some() {
            return nested;
        }
    }
    find_field(value, "status").and_then(safe_error_code_from)
}

fn extract_safe_error_code(value: &Value) -> Option<String> {
    extract_safe_error_code_at(value, 0)
}

fn has_explicit_server_error(value: &Value) -> bool {
    if !value.is_object() {
        return false;
    }
    for key in ["errorDetails", "error", "errorMessage"] {
        if let Some(field) = find_field(value, key) {
            if value_has_error_content(field, 0) {
                return true;
            }
        }
    }
    if let Some(status) = find_field(value, "status").and_then(Value::as_str) {
        let status = status.trim();
        if ["error", "failed", "failure"]
            .iter()
            .any(|failure| status.eq_ignore_ascii_case(failure))
        {
            return true;
        }
    }
    false
}

fn is_pending_token(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("null")
        || trimmed.eq_ignore_ascii_case("retry")
}

enum SdpOutcome {
    Pending(&'static str),
    Ready(String, &'static str),
    ServerError(&'static str),
}

fn classify_sdp_string(text: &str, exchange_context: bool, depth: u8) -> SdpOutcome {
    let trimmed = text.trim();
    if is_pending_token(trimmed) {
        return SdpOutcome::Pending("pending");
    }
    if trimmed.starts_with("v=0") {
        return SdpOutcome::Ready(
            text.trim_start().to_string(),
            if exchange_context {
                "exchange-sdp"
            } else {
                "json-sdp"
            },
        );
    }
    if depth < 2
        && (trimmed.starts_with('{') || trimmed.starts_with('[') || trimmed.starts_with('"'))
    {
        if let Ok(inner) = serde_json::from_str::<Value>(trimmed) {
            return classify_sdp_value(&inner, exchange_context, depth + 1);
        }
    }
    SdpOutcome::Pending("unknown-nonempty")
}

fn classify_sdp_exchange_field(exchange: &Value, depth: u8) -> SdpOutcome {
    match exchange {
        Value::Null => SdpOutcome::Pending("pending"),
        Value::String(text) => classify_sdp_string(text, true, depth),
        Value::Object(_) => classify_sdp_value(exchange, true, depth + 1),
        _ => SdpOutcome::Pending("unknown-nonempty"),
    }
}

fn classify_sdp_value(value: &Value, exchange_context: bool, depth: u8) -> SdpOutcome {
    if depth > 2 {
        return SdpOutcome::Pending("unknown-nonempty");
    }
    match value {
        Value::Null => SdpOutcome::Pending("pending"),
        Value::String(text) => classify_sdp_string(text, exchange_context, depth),
        Value::Object(_) => {
            let pending_status = find_field(value, "status")
                .and_then(Value::as_str)
                .map(|status| status.trim().to_ascii_lowercase())
                .is_some_and(|status| status == "retry" || status == "pending");
            let answer = find_field(value, "sdp")
                .and_then(Value::as_str)
                .map(str::trim_start)
                .filter(|sdp| sdp.starts_with("v=0"));
            if exchange_context {
                if let Some(sdp) = answer {
                    return SdpOutcome::Ready(sdp.to_string(), "exchange-object");
                }
                if has_explicit_server_error(value) {
                    return SdpOutcome::ServerError("exchange-object");
                }
            } else {
                // A usable answer wins over any error metadata sent with it.
                let nested = find_field(value, "exchangeResponse")
                    .map(|exchange| classify_sdp_exchange_field(exchange, depth));
                if let Some(ready @ SdpOutcome::Ready(..)) = nested {
                    return ready;
                }
                if let Some(sdp) = answer {
                    return SdpOutcome::Ready(sdp.to_string(), "object-sdp");
                }
                if has_explicit_server_error(value) {
                    return SdpOutcome::ServerError("unknown-nonempty");
                }
                if let Some(outcome) = nested {
                    return outcome;
                }
            }
            if pending_status {
                return SdpOutcome::Pending("pending");
            }
            SdpOutcome::Pending("unknown-nonempty")
        }
        _ => SdpOutcome::Pending("unknown-nonempty"),
    }
}

fn classify_sdp_response(
    status: u16,
    raw: &str,
) -> Result<(Exchange<String>, ExchangeDiagnostics), String> {
    let body_bytes = raw.len();
    let trimmed = raw.trim();
    if status == 204 || trimmed.is_empty() {
        return Ok((
            Exchange::Pending,
            exchange_diag(status, body_bytes, "empty"),
        ));
    }
    if trimmed.starts_with("v=0") {
        return Ok((
            Exchange::Ready(raw.trim_start().to_string()),
            exchange_diag(status, body_bytes, "raw-sdp"),
        ));
    }
    let value: Value = match serde_json::from_str(trimmed) {
        Ok(value) => value,
        Err(_) => {
            return Ok((
                Exchange::Pending,
                exchange_diag(status, body_bytes, "unknown-nonempty"),
            ));
        }
    };
    match classify_sdp_value(&value, false, 0) {
        SdpOutcome::Pending(shape) => {
            Ok((Exchange::Pending, exchange_diag(status, body_bytes, shape)))
        }
        SdpOutcome::Ready(sdp, shape) => Ok((
            Exchange::Ready(sdp),
            exchange_diag(status, body_bytes, shape),
        )),
        SdpOutcome::ServerError(shape) => match extract_safe_error_code(&value) {
            Some(code) => Err(format!(
                "SDP server error (HTTP {status}, shape={shape}, code={code})"
            )),
            None => Err(format!("SDP server error (HTTP {status}, shape={shape})")),
        },
    }
}

fn is_raw_ice_candidate(text: &str) -> bool {
    strip_candidate_prefix(text).is_some()
}

fn raw_candidate_payload(text: &str) -> IceCandidatePayload {
    IceCandidatePayload {
        candidate: text.trim().to_string(),
        sdp_mid: None,
        sdp_m_line_index: None,
    }
}

fn parse_optional_index(value: Option<&Value>) -> Option<u32> {
    match value? {
        Value::Number(number) => number.as_u64().and_then(|index| u32::try_from(index).ok()),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                trimmed.parse::<u32>().ok()
            }
        }
        _ => None,
    }
}

fn parse_ice_object_candidate(value: &Value) -> Option<IceCandidatePayload> {
    if !value.is_object() {
        return None;
    }
    let candidate = value_str(value, "candidate")?;
    let candidate = candidate.trim().to_string();
    if candidate.is_empty() {
        return None;
    }
    let sdp_mid = value_str(value, "sdpMid").filter(|mid| !mid.is_empty());
    let sdp_m_line_index = parse_optional_index(find_field(value, "sdpMLineIndex"));
    Some(IceCandidatePayload {
        candidate,
        sdp_mid,
        sdp_m_line_index,
    })
}

fn collect_ice_string_entry(text: &str, depth: u8, out: &mut Vec<IceCandidatePayload>) {
    let trimmed = text.trim();
    if is_pending_token(trimmed) {
        return;
    }
    if is_raw_ice_candidate(trimmed) {
        out.push(raw_candidate_payload(trimmed));
        return;
    }
    if depth < 2
        && (trimmed.starts_with('{') || trimmed.starts_with('[') || trimmed.starts_with('"'))
    {
        if let Ok(inner) = serde_json::from_str::<Value>(trimmed) {
            collect_ice_container(&inner, depth + 1, out);
        }
    }
}

fn collect_ice_candidate_field(field: &Value, depth: u8, out: &mut Vec<IceCandidatePayload>) {
    match field {
        Value::Array(items) => {
            for item in items {
                collect_ice_container(item, depth, out);
            }
        }
        Value::String(text) => collect_ice_string_entry(text, depth, out),
        Value::Object(_) => {
            if let Some(payload) = parse_ice_object_candidate(field) {
                out.push(payload);
            } else {
                collect_ice_container(field, depth + 1, out);
            }
        }
        _ => {}
    }
}

fn collect_ice_container(value: &Value, depth: u8, out: &mut Vec<IceCandidatePayload>) {
    if depth > 2 {
        return;
    }
    match value {
        Value::Null => {}
        Value::String(text) => collect_ice_string_entry(text, depth, out),
        Value::Array(items) => {
            for item in items {
                collect_ice_container(item, depth, out);
            }
        }
        Value::Object(_) => {
            if let Some(payload) = parse_ice_object_candidate(value) {
                out.push(payload);
                return;
            }
            if let Some(candidate) = find_field(value, "candidate") {
                collect_ice_candidate_field(candidate, depth, out);
            }
            if let Some(candidates) = find_field(value, "candidates") {
                collect_ice_candidate_field(candidates, depth, out);
            }
        }
        _ => {}
    }
}

enum IceOutcome {
    Pending(&'static str),
    Candidates(Vec<IceCandidatePayload>, &'static str),
    ServerError(&'static str),
}

fn classify_ice_string(text: &str, exchange_context: bool, depth: u8) -> IceOutcome {
    let trimmed = text.trim();
    if is_pending_token(trimmed) {
        return IceOutcome::Pending("pending");
    }
    if is_raw_ice_candidate(trimmed) {
        return IceOutcome::Candidates(vec![raw_candidate_payload(trimmed)], "raw-candidate");
    }
    if depth < 2
        && (trimmed.starts_with('{') || trimmed.starts_with('[') || trimmed.starts_with('"'))
    {
        if let Ok(inner) = serde_json::from_str::<Value>(trimmed) {
            return classify_ice_value(&inner, exchange_context, depth + 1);
        }
    }
    IceOutcome::Pending("unknown-nonempty")
}

/// Candidates win over error metadata; errors only matter without a payload.
fn classify_ice_direct_object(value: &Value, depth: u8) -> IceOutcome {
    match extract_ice_direct_object(value, depth) {
        found @ IceOutcome::Candidates(..) => found,
        _ if has_explicit_server_error(value) => IceOutcome::ServerError("unknown-nonempty"),
        other => other,
    }
}

fn extract_ice_direct_object(value: &Value, depth: u8) -> IceOutcome {
    let candidate_field = find_field(value, "candidate");
    let candidates_field = find_field(value, "candidates");
    if candidate_field.is_none() && candidates_field.is_none() {
        if let Some(status) = find_field(value, "status").and_then(Value::as_str) {
            let lower = status.trim().to_ascii_lowercase();
            if lower == "retry" || lower == "pending" {
                return IceOutcome::Pending("pending");
            }
        }
        return IceOutcome::Pending("unknown-nonempty");
    }
    let mut out = Vec::new();
    let mut shape = "candidate-object";
    if let Some(field) = candidate_field {
        if field.is_null() {
            if candidates_field.is_none() {
                return IceOutcome::Pending("pending");
            }
        } else if field.is_string()
            && candidates_field.is_none()
            && parse_ice_object_candidate(value).is_some()
        {
            if let Some(payload) = parse_ice_object_candidate(value) {
                return IceOutcome::Candidates(vec![payload], "candidate-object");
            }
        } else {
            if field.is_array() {
                shape = "candidate-array";
            }
            collect_ice_candidate_field(field, depth, &mut out);
        }
    }
    if let Some(field) = candidates_field {
        if field.is_null() && out.is_empty() {
            return IceOutcome::Pending("pending");
        }
        if field.is_array() {
            shape = "candidates-array";
        } else if candidate_field.is_none() {
            shape = "candidate-object";
        }
        collect_ice_candidate_field(field, depth, &mut out);
    }
    if out.is_empty() {
        IceOutcome::Pending("pending")
    } else {
        IceOutcome::Candidates(out, shape)
    }
}

fn classify_ice_exchange_field(exchange: &Value, depth: u8) -> IceOutcome {
    match exchange {
        Value::Null => IceOutcome::Pending("pending"),
        Value::String(text) => {
            let trimmed = text.trim();
            if is_pending_token(trimmed) {
                return IceOutcome::Pending("pending");
            }
            if is_raw_ice_candidate(trimmed) {
                return IceOutcome::Candidates(
                    vec![raw_candidate_payload(trimmed)],
                    "raw-candidate",
                );
            }
            if depth < 2
                && (trimmed.starts_with('{')
                    || trimmed.starts_with('[')
                    || trimmed.starts_with('"'))
            {
                if let Ok(inner) = serde_json::from_str::<Value>(trimmed) {
                    return classify_ice_value(&inner, true, depth + 1);
                }
            }
            IceOutcome::Pending("unknown-nonempty")
        }
        Value::Array(_) => {
            let mut out = Vec::new();
            collect_ice_container(exchange, depth, &mut out);
            if out.is_empty() {
                IceOutcome::Pending("pending")
            } else {
                IceOutcome::Candidates(out, "exchange-array")
            }
        }
        Value::Object(_) => {
            let mut out = Vec::new();
            collect_ice_container(exchange, depth, &mut out);
            if out.is_empty() {
                if has_explicit_server_error(exchange) {
                    return IceOutcome::ServerError("exchange-object");
                }
                IceOutcome::Pending("pending")
            } else {
                IceOutcome::Candidates(out, "exchange-object")
            }
        }
        _ => IceOutcome::Pending("unknown-nonempty"),
    }
}

fn classify_ice_value(value: &Value, exchange_context: bool, depth: u8) -> IceOutcome {
    if depth > 2 {
        return IceOutcome::Pending("unknown-nonempty");
    }
    match value {
        Value::Null => IceOutcome::Pending("pending"),
        Value::String(text) => classify_ice_string(text, exchange_context, depth),
        Value::Array(_) => {
            let mut out = Vec::new();
            collect_ice_container(value, depth, &mut out);
            if out.is_empty() {
                IceOutcome::Pending("pending")
            } else {
                IceOutcome::Candidates(
                    out,
                    if exchange_context {
                        "exchange-array"
                    } else {
                        "ice-array"
                    },
                )
            }
        }
        Value::Object(_) => {
            let outcome = if exchange_context {
                let mut out = Vec::new();
                collect_ice_container(value, depth, &mut out);
                if out.is_empty() {
                    IceOutcome::Pending("pending")
                } else {
                    IceOutcome::Candidates(out, "exchange-object")
                }
            } else if let Some(exchange) = find_field(value, "exchangeResponse") {
                classify_ice_exchange_field(exchange, depth)
            } else {
                classify_ice_direct_object(value, depth)
            };
            match outcome {
                found @ IceOutcome::Candidates(..) => found,
                _ if has_explicit_server_error(value) => {
                    IceOutcome::ServerError(if exchange_context {
                        "exchange-object"
                    } else {
                        "unknown-nonempty"
                    })
                }
                other => other,
            }
        }
        _ => IceOutcome::Pending("unknown-nonempty"),
    }
}

fn classify_ice_response(
    status: u16,
    raw: &str,
) -> Result<(Exchange<Vec<IceCandidatePayload>>, ExchangeDiagnostics), String> {
    let body_bytes = raw.len();
    let trimmed = raw.trim();
    if status == 204 || trimmed.is_empty() {
        return Ok((
            Exchange::Pending,
            exchange_diag(status, body_bytes, "empty"),
        ));
    }
    if is_raw_ice_candidate(trimmed) {
        return Ok((
            Exchange::Ready(vec![raw_candidate_payload(trimmed)]),
            exchange_diag(status, body_bytes, "raw-candidate"),
        ));
    }
    let value: Value = match serde_json::from_str(trimmed) {
        Ok(value) => value,
        Err(_) => {
            return Ok((
                Exchange::Pending,
                exchange_diag(status, body_bytes, "unknown-nonempty"),
            ));
        }
    };
    match classify_ice_value(&value, false, 0) {
        IceOutcome::Pending(shape) => {
            Ok((Exchange::Pending, exchange_diag(status, body_bytes, shape)))
        }
        IceOutcome::Candidates(candidates, shape) => Ok((
            Exchange::Ready(candidates),
            exchange_diag(status, body_bytes, shape),
        )),
        IceOutcome::ServerError(shape) => match extract_safe_error_code(&value) {
            Some(code) => Err(format!(
                "ICE server error (HTTP {status}, shape={shape}, code={code})"
            )),
            None => Err(format!("ICE server error (HTTP {status}, shape={shape})")),
        },
    }
}

fn sdp_offer_payload(offer_sdp: &str) -> Value {
    json!({
        "messageType": "offer",
        "sdp": offer_sdp,
        "configuration": {
            "chatConfiguration": {
                "bytesPerSample": 2,
                "expectedClipDurationMs": 20,
                "format": {
                    "codec": "opus",
                    "container": "webm"
                },
                "numChannels": 1,
                "sampleFrequencyHz": 24000
            },
            "chat": {
                "minVersion": 1,
                "maxVersion": 1
            },
            "control": {
                "minVersion": 1,
                "maxVersion": 3
            },
            "input": {
                "minVersion": 1,
                "maxVersion": 8
            },
            "message": {
                "minVersion": 1,
                "maxVersion": 1
            }
        }
    })
}

fn voice_offer_payload(offer_sdp: &str) -> Value {
    json!({
        "messageType": "offer",
        "sdp": offer_sdp,
        "configuration": { "isMediaStreamsChatRenegotiation": true }
    })
}

impl XboxApiClient {
    /// Creates an API client for the given GSSV host and offering token.
    pub fn new(base_host: String, gs_token: String, locale: String, force_1080p: bool) -> Self {
        Self {
            agent: crate::auth::build_http_agent(),
            base_host: base_host.trim().trim_end_matches('/').to_string(),
            gs_token,
            locale,
            force_1080p,
            bypass_ip: None,
            session_host: Arc::default(),
        }
    }

    /// Sets the optional `X-Forwarded-For` bypass IP used for cloud requests.
    pub fn with_bypass_ip(mut self, bypass_ip: Option<String>) -> Self {
        self.bypass_ip = bypass_ip
            .map(|ip| ip.trim().to_string())
            .filter(|ip| !ip.is_empty());
        self
    }

    /// First part of the server name, such as `eus`, which the log can show.
    pub fn server_name(&self) -> Option<String> {
        let url = Url::parse(&self.base_host).ok()?;
        url.host_str()?.split('.').next().map(str::to_string)
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}/{}", self.base_host, path.trim_start_matches('/'))
    }

    fn session_endpoint(&self, session_path: &str, action: &str) -> String {
        let path = normalize_session_path(session_path);
        let moved = self
            .session_host
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let host = moved.as_deref().unwrap_or(&self.base_host);
        let action = action.trim_start_matches('/');
        if action.is_empty() {
            format!("{host}/{path}")
        } else {
            format!("{host}/{path}/{action}")
        }
    }

    fn with_auth_headers<B>(
        &self,
        mut request: ureq::RequestBuilder<B>,
    ) -> ureq::RequestBuilder<B> {
        let token = self.gs_token.as_str();
        request = request
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header("X-Gssv-Client", "XboxComBrowser")
            .header(
                "X-MS-Device-Info",
                build_device_info_header(self.force_1080p),
            )
            .header("User-Agent", crate::auth::DESKTOP_USER_AGENT);
        if let Some(ip) = self.bypass_ip.as_deref() {
            request = request.header("X-Forwarded-For", ip);
        }
        request
    }

    fn send_get(&self, url: &str, context: &str) -> Result<(u16, String), String> {
        let response = self
            .with_auth_headers(self.agent.get(url))
            .call()
            .map_err(|err| format!("{context} request failed: {err}"))?;
        read_response(response, context)
    }

    fn send_post_raw(&self, url: &str, body: &str, context: &str) -> Result<(u16, String), String> {
        let response = self
            .with_auth_headers(self.agent.post(url))
            .send(body)
            .map_err(|err| format!("{context} request failed: {err}"))?;
        read_response(response, context)
    }

    fn send_json(
        &self,
        url: &str,
        payload: &Value,
        context: &str,
    ) -> Result<(u16, String), String> {
        let body = serde_json::to_string(payload)
            .map_err(|err| format!("Failed to encode {context} request: {err}"))?;
        self.send_post_raw(url, &body, context)
    }

    fn send_delete(&self, url: &str, context: &str) -> Result<(u16, String), String> {
        let response = self
            .with_auth_headers(self.agent.delete(url))
            .call()
            .map_err(|err| format!("{context} request failed: {err}"))?;
        read_response(response, context)
    }

    /// Lists the user's consoles available for Remote Play.
    pub fn list_consoles(&self) -> Result<Vec<ConsoleInfo>, String> {
        let url = self.endpoint("/v6/servers/home?mr=50");
        let (status, raw) = self.send_get(&url, "List consoles")?;
        if !(200..300).contains(&status) {
            return Err(api_error("List consoles", status, &raw));
        }
        let value: Value = serde_json::from_str(&raw)
            .map_err(|_| "List consoles response was not valid JSON".to_string())?;
        let items = response_items(&value, &["results", "servers"]);
        Ok(items.iter().filter_map(parse_console).collect())
    }

    /// Lists the Xbox Cloud Gaming catalog and hydrates product metadata.
    pub fn list_cloud_titles(&self) -> Result<Vec<CloudTitle>, String> {
        self.list_cloud_titles_with_status(None)
            .map(|(titles, _warning)| titles)
    }

    /// Lists the Xbox Cloud Gaming catalog and returns an optional hydration
    /// warning when partial product metadata could not be loaded.
    ///
    /// `on_first` gets a few finished games long before the rest are ready.
    pub fn list_cloud_titles_with_status(
        &self,
        on_first: Option<&(dyn Fn(Vec<CloudTitle>) + Sync)>,
    ) -> Result<(Vec<CloudTitle>, Option<String>), String> {
        // Without a page size: asking for one returns that many and no more.
        let first_url = self.endpoint("/v2/titles");
        let mut pagination = CatalogPagination::new(&first_url, &self.base_host)?;
        let listed = std::thread::scope(|scope| {
            // Public, so they need not wait for the account's own catalog.
            let lists = CLOUD_LIST_IDS.map(|id| scope.spawn(move || self.fetch_cloud_list(id)));
            while let Some(page_url) = pagination.next_page_url() {
                let (status, raw) = self.send_get(&page_url, "List cloud titles")?;
                if !(200..300).contains(&status) {
                    return Err(api_error("List cloud titles", status, &raw));
                }
                let page = parse_cloud_titles_page(&raw)?;
                if pagination.apply_page(page).is_none() {
                    break;
                }
            }
            Ok(lists
                .into_iter()
                .filter_map(|list| list.join().ok()?.ok())
                .flatten()
                .collect())
        })?;
        let truncated = pagination.truncated;
        let mut titles = pagination.titles;
        let mut warning = std::thread::scope(|scope| {
            if let Some(on_first) = on_first {
                let mut first = titles.clone();
                first.sort_by_key(|title| title.name.to_lowercase());
                first.truncate(CATALOG_FIRST_TITLES);
                scope.spawn(move || {
                    self.hydrate_cloud_titles(&mut first);
                    if !first.is_empty() {
                        on_first(first);
                    }
                });
            }
            self.complete_cloud_titles(&mut titles, listed);
            self.hydrate_cloud_titles(&mut titles)
        });
        if truncated {
            let ceiling = crate::i18n::tr(
                "El catálogo es demasiado grande y se muestra incompleto",
                "The catalog is too large and is shown incomplete",
                "O catálogo é grande demais e aparece incompleto",
            );
            warning = Some(match warning {
                Some(previous) => format!("{previous} · {ceiling}"),
                None => ceiling.to_string(),
            });
        }
        Ok((titles, warning))
    }

    /// The account's catalog can leave games out, so the ones Xbox lists in
    /// public are looked up too. What cannot be looked up is left out.
    fn complete_cloud_titles(&self, titles: &mut Vec<CloudTitle>, listed: Vec<String>) {
        let missing = missing_products(titles, listed);
        let batches: Vec<&[String]> = missing.chunks(CATALOG_PAGE_SIZE).collect();
        if batches.is_empty() {
            return;
        }
        let per_worker = batches.len().div_ceil(CATALOG_HYDRATION_WORKERS);
        let found: Vec<CloudTitle> = std::thread::scope(|scope| {
            let workers: Vec<_> = batches
                .chunks(per_worker)
                .map(|group| {
                    scope.spawn(move || {
                        let lookups = group.iter().map(|batch| self.lookup_cloud_titles(batch));
                        lookups.filter_map(Result::ok).flatten().collect::<Vec<_>>()
                    })
                })
                .collect();
            workers
                .into_iter()
                .filter_map(|worker| worker.join().ok())
                .flatten()
                .collect()
        });
        add_playable_titles(titles, found);
    }

    fn fetch_cloud_list(&self, id: &str) -> Result<Vec<String>, String> {
        let response = self
            .agent
            .get(format!("{CLOUD_LIST_URL}{id}"))
            .header("Accept", "application/json")
            .header("User-Agent", crate::auth::DESKTOP_USER_AGENT)
            .call()
            .map_err(|err| format!("Cloud list request failed: {err}"))?;
        let (status, raw) = read_response(response, "Cloud list")?;
        if !(200..300).contains(&status) {
            return Err(api_error("Cloud list", status, &raw));
        }
        serde_json::from_str(&raw)
            .map(|value| parse_cloud_list(&value))
            .map_err(|_| "Cloud list response was not valid JSON".to_string())
    }

    /// What this account may do with some store products.
    fn lookup_cloud_titles(&self, product_ids: &[String]) -> Result<Vec<CloudTitle>, String> {
        let payload = json!({ "alternateIds": product_ids, "alternateIdType": "productId" });
        let (status, raw) =
            self.send_json(&self.endpoint("/v2/titles"), &payload, "Look up titles")?;
        if !(200..300).contains(&status) {
            return Err(api_error("Look up titles", status, &raw));
        }
        parse_cloud_titles_page(&raw).map(|page| page.titles)
    }

    fn hydrate_cloud_titles(&self, titles: &mut [CloudTitle]) -> Option<String> {
        let mut product_ids: Vec<String> = titles
            .iter()
            .map(|title| title.product_id.clone())
            .filter(|product_id| !product_id.is_empty())
            .collect();
        product_ids.sort();
        product_ids.dedup();
        if product_ids.is_empty() {
            return None;
        }

        let (metadata, mut failed) = self.fetch_catalog_batches(&product_ids, self.locale.as_str());
        for title in titles.iter_mut() {
            if let Some(entry) = metadata.get(&title.product_id.to_ascii_uppercase()) {
                apply_catalog_metadata(title, entry, true);
            }
        }

        if !self.locale.eq_ignore_ascii_case("en-US") {
            let mut missing_ids: Vec<String> = titles
                .iter()
                .filter(|title| {
                    !title.product_id.is_empty()
                        && (title.box_art_url.is_none() || title.name == title.title_id)
                })
                .map(|title| title.product_id.clone())
                .collect();
            missing_ids.sort();
            missing_ids.dedup();
            if !missing_ids.is_empty() {
                let (fallback, fallback_failed) = self.fetch_catalog_batches(&missing_ids, "en-US");
                failed |= fallback_failed;
                for title in titles.iter_mut() {
                    if let Some(entry) = fallback.get(&title.product_id.to_ascii_uppercase()) {
                        apply_catalog_metadata(title, entry, false);
                    }
                }
            }
        }

        if failed {
            Some(
                crate::i18n::tr(
                    "No se pudieron cargar algunos datos del catálogo",
                    "Some catalog metadata could not be loaded",
                    "Não foi possível carregar alguns dados do catálogo",
                )
                .to_string(),
            )
        } else {
            None
        }
    }

    /// Fetches product metadata in batches over a small scoped worker pool.
    /// Each failed batch is retried once; the flag reports unrecovered batches.
    fn fetch_catalog_batches(
        &self,
        product_ids: &[String],
        language: &str,
    ) -> (HashMap<String, CatalogMetadata>, bool) {
        let mut metadata = HashMap::new();
        let mut failed = false;
        let batches: Vec<&[String]> = product_ids.chunks(CATALOG_PAGE_SIZE).collect();
        if batches.is_empty() {
            return (metadata, failed);
        }
        let per_worker = batches.len().div_ceil(CATALOG_HYDRATION_WORKERS);
        std::thread::scope(|scope| {
            let workers: Vec<_> = batches
                .chunks(per_worker)
                .map(|group| {
                    scope.spawn(move || {
                        let mut found = HashMap::new();
                        let mut failed = false;
                        for batch in group {
                            match self
                                .fetch_catalog_products(batch, language)
                                .or_else(|_| self.fetch_catalog_products(batch, language))
                            {
                                Ok(products) => found.extend(products),
                                Err(_) => failed = true,
                            }
                        }
                        (found, failed)
                    })
                })
                .collect();
            for worker in workers {
                match worker.join() {
                    Ok((found, worker_failed)) => {
                        metadata.extend(found);
                        failed |= worker_failed;
                    }
                    Err(_) => failed = true,
                }
            }
        });
        (metadata, failed)
    }

    fn fetch_catalog_products(
        &self,
        product_ids: &[String],
        language: &str,
    ) -> Result<HashMap<String, CatalogMetadata>, String> {
        self.post_catalog(CATALOG_PRODUCTS_URL, product_ids, language)
            .map(|value| parse_catalog_products(&value))
    }

    /// Description, studio and wide artwork of one game from the public catalog.
    pub fn title_details(&self, product_id: &str) -> Result<TitleDetails, String> {
        let ids = [product_id.to_string()];
        let value = self.post_catalog(CATALOG_DETAILS_URL, &ids, &self.locale)?;
        parse_title_details(&value, product_id)
            .ok_or_else(|| "The catalog has no details for this game".to_string())
    }

    /// Queries the public product catalog, which takes no account token.
    fn post_catalog(
        &self,
        url: &str,
        product_ids: &[String],
        language: &str,
    ) -> Result<Value, String> {
        let url = url.replace("{language}", language);
        let payload = json!({ "Products": product_ids });
        let body = serde_json::to_string(&payload)
            .map_err(|err| format!("Failed to encode catalog request: {err}"))?;
        let mut response = self
            .agent
            .post(url.as_str())
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("ms-cv", "0")
            .header("Calling-App-Name", "Xbox Cloud Gaming Web")
            .header("Calling-App-Version", "24.17.63")
            .header("User-Agent", crate::auth::DESKTOP_USER_AGENT)
            .send(body.as_str())
            .map_err(|err| format!("Catalog request failed: {err}"))?;
        let status = response.status().as_u16();
        let raw = response
            .body_mut()
            .read_to_string()
            .map_err(|err| format!("Failed to read catalog response: {err}"))?;
        if !(200..300).contains(&status) {
            return Err(api_error("Catalog request", status, &raw));
        }
        serde_json::from_str(&raw).map_err(|_| "Catalog response was not valid JSON".to_string())
    }

    /// Sample catalog for the interface preview, from public product ids.
    #[cfg(feature = "preview")]
    pub fn preview_titles(&self, product_ids: &[String]) -> Vec<CloudTitle> {
        let mut titles: Vec<CloudTitle> = product_ids
            .iter()
            .enumerate()
            .map(|(index, id)| CloudTitle {
                title_id: id.clone(),
                product_id: id.clone(),
                name: id.clone(),
                box_art_url: None,
                artwork_kind: ArtworkKind::Unknown,
                alternate_art_url: None,
                has_entitlement: index % 9 != 4,
                game_pass: Some(true),
            })
            .collect();
        let _ = self.hydrate_cloud_titles(&mut titles);
        titles
    }

    /// Body of the `/play` request; `osName` matches the device info header.
    fn start_session_payload(&self, kind: StreamKind, target_id: &str) -> Value {
        let is_cloud = matches!(kind, StreamKind::Cloud);
        let title_id = if is_cloud { target_id } else { "" };
        let server_id = if is_cloud { "" } else { target_id };
        json!({
            "clientSessionId": "",
            "titleId": title_id,
            "systemUpdateGroup": "",
            "settings": {
                "nanoVersion": "V3;WebrtcTransport.dll",
                "enableOptionalDataCollection": false,
                "enableTextToSpeech": false,
                "highContrast": 0,
                "locale": self.locale.as_str(),
                "useIceConnection": false,
                "timezoneOffsetMinutes": 0,
                "sdkType": "web",
                "osName": os_name(self.force_1080p)
            },
            "serverId": server_id,
            "fallbackRegionNames": []
        })
    }

    /// Starts a new cloud or remote play session.
    pub fn start_session(
        &self,
        kind: StreamKind,
        target_id: &str,
    ) -> Result<StartSessionResponse, String> {
        let session_kind = match kind {
            StreamKind::Cloud => "cloud",
            StreamKind::Home => "home",
        };
        self.session_host
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let payload = self.start_session_payload(kind, target_id);
        let url = self.endpoint(&format!("/v5/sessions/{session_kind}/play"));
        let (status, raw) = self.send_json(&url, &payload, "Start session")?;
        if !(200..300).contains(&status) {
            return Err(api_error("Start session", status, &raw));
        }
        let failed = |reason: String| format!("Start session failed (HTTP {status}): {reason}");
        let mut session = parse_start_session(&raw, session_kind).map_err(failed)?;
        // The address may come whole, server included.
        if let Ok(address) = Url::parse(&session.session_path) {
            let host = xbox_origin(address.as_str())
                .ok_or_else(|| failed("the session is outside Xbox Live".to_string()))?;
            self.move_session(host);
            session.session_path = address.path().to_string();
        }
        Ok(session)
    }

    /// Fetches the state for an existing session.
    pub fn get_session_state(&self, session_path: &str) -> Result<SessionStateResponse, String> {
        let url = self.session_endpoint(session_path, "state");
        let (status, raw) = self.send_get(&url, "Get session state")?;
        if !(200..300).contains(&status) {
            return Err(api_error("Get session state", status, &raw));
        }
        let mut response = serde_json::from_str::<SessionStateResponse>(&raw)
            .map_err(|_| "Session state response was not valid JSON".to_string())?;
        response.transfer_uri = response.transfer_uri.as_deref().and_then(xbox_origin);
        if let Some(host) = response.transfer_uri.clone() {
            self.move_session(host);
        }
        Ok(response)
    }

    fn move_session(&self, host: String) {
        self.session_host
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(host);
    }

    /// Fetches `/configuration` after provisioning and returns the clamped
    /// `keepAlivePulseInSeconds` interval when present.
    pub fn get_session_configuration(&self, session_path: &str) -> Result<Option<u64>, String> {
        let url = self.session_endpoint(session_path, "configuration");
        let (status, raw) = self.send_get(&url, "Get session configuration")?;
        if !(200..300).contains(&status) {
            return Err(api_error("Get session configuration", status, &raw));
        }
        if raw.trim().is_empty() {
            return Ok(None);
        }
        let value: Value = serde_json::from_str(&raw)
            .map_err(|_| "Session configuration response was not valid JSON".to_string())?;
        let pulse = find_field(&value, "keepAlivePulseInSeconds")
            .and_then(|field| field.as_u64().or_else(|| field.as_f64().map(|v| v as u64)))
            .map(|secs| secs.clamp(5, 120));
        Ok(pulse)
    }

    /// Sends the MSAL user token used to connect to a console session.
    pub fn send_msal_connect(&self, session_path: &str, user_token: &str) -> Result<(), String> {
        let url = self.session_endpoint(session_path, "connect");
        let payload = json!({ "userToken": user_token });
        let (status, raw) = self.send_json(&url, &payload, "Connect session")?;
        if !(200..300).contains(&status) {
            return Err(api_error("Connect session", status, &raw));
        }
        Ok(())
    }

    /// Posts a WebRTC SDP offer and classifies the response for any 2xx status.
    pub fn post_sdp_diagnostic(
        &self,
        session_path: &str,
        offer_sdp: &str,
    ) -> Result<(Exchange<String>, ExchangeDiagnostics), String> {
        self.exchange_offer(session_path, &sdp_offer_payload(offer_sdp))
    }

    /// Tells a running session that the audio now carries the player's voice.
    pub fn post_voice_offer(
        &self,
        session_path: &str,
        offer_sdp: &str,
    ) -> Result<(Exchange<String>, ExchangeDiagnostics), String> {
        self.exchange_offer(session_path, &voice_offer_payload(offer_sdp))
    }

    fn exchange_offer(
        &self,
        session_path: &str,
        payload: &Value,
    ) -> Result<(Exchange<String>, ExchangeDiagnostics), String> {
        let url = self.session_endpoint(session_path, "sdp");
        let (status, raw) = self.send_json(&url, payload, "Send SDP offer")?;
        if !(200..300).contains(&status) {
            return Err(api_error("Send SDP offer", status, &raw));
        }
        classify_sdp_response(status, &raw)
    }

    /// Posts a WebRTC SDP offer and returns an inline answer when ready.
    pub fn post_sdp_offer(
        &self,
        session_path: &str,
        offer_sdp: &str,
    ) -> Result<Option<String>, String> {
        let (exchange, _diagnostics) = self.post_sdp_diagnostic(session_path, offer_sdp)?;
        Ok(match exchange {
            Exchange::Pending => None,
            Exchange::Ready(sdp) => Some(sdp),
        })
    }

    /// Polls for the SDP answer and classifies the response for any 2xx status.
    pub fn poll_sdp_diagnostic(
        &self,
        session_path: &str,
    ) -> Result<(Exchange<String>, ExchangeDiagnostics), String> {
        let url = self.session_endpoint(session_path, "sdp");
        let (status, raw) = self.send_get(&url, "Poll SDP answer")?;
        if !(200..300).contains(&status) {
            return Err(api_error("Poll SDP answer", status, &raw));
        }
        classify_sdp_response(status, &raw)
    }

    /// Polls for the SDP answer; pending states yield `None`.
    pub fn poll_sdp_answer(&self, session_path: &str) -> Result<Option<String>, String> {
        let (exchange, _diagnostics) = self.poll_sdp_diagnostic(session_path)?;
        Ok(match exchange {
            Exchange::Pending => None,
            Exchange::Ready(sdp) => Some(sdp),
        })
    }

    /// Posts local ICE candidates to the session.
    pub fn post_ice_candidates(
        &self,
        session_path: &str,
        candidates: &[IceCandidatePayload],
    ) -> Result<(), String> {
        if candidates.is_empty() {
            return Ok(());
        }
        let url = self.session_endpoint(session_path, "ice");
        let payload = json!({
            "messageType": "iceCandidate",
            "candidate": candidates
        });
        let (status, raw) = self.send_json(&url, &payload, "Send ICE candidates")?;
        if !(200..300).contains(&status) {
            return Err(api_error("Send ICE candidates", status, &raw));
        }
        Ok(())
    }

    /// Polls remote ICE candidates with validation, Teredo handling and
    /// IPv4/IPv6 ordering diagnostics.
    pub fn poll_ice_candidates_diagnostic(
        &self,
        session_path: &str,
        kind: StreamKind,
        prefer_ipv6: bool,
    ) -> Result<(Exchange<Vec<IceCandidatePayload>>, ExchangeDiagnostics), String> {
        let url = self.session_endpoint(session_path, "ice");
        let (status, raw) = self.send_get(&url, "Poll ICE candidates")?;
        if !(200..300).contains(&status) {
            return Err(api_error("Poll ICE candidates", status, &raw));
        }
        let (exchange, diagnostics) = classify_ice_response(status, &raw)?;
        let exchange = match exchange {
            Exchange::Pending => Exchange::Pending,
            Exchange::Ready(candidates) => {
                Exchange::Ready(prepare_remote_candidates(candidates, kind, prefer_ipv6))
            }
        };
        Ok((exchange, diagnostics))
    }

    /// Polls for remote ICE candidates; pending states yield `None`.
    pub fn poll_ice_candidates(
        &self,
        session_path: &str,
    ) -> Result<Option<Vec<IceCandidatePayload>>, String> {
        let (exchange, _diagnostics) =
            self.poll_ice_candidates_diagnostic(session_path, StreamKind::Home, false)?;
        Ok(match exchange {
            Exchange::Pending => None,
            Exchange::Ready(candidates) => Some(candidates),
        })
    }

    /// Tells Xbox the session is still in use. The body is an empty object, as
    /// the request says it carries JSON and Remote Play answers 400 to nothing.
    pub fn send_keepalive(&self, session_path: &str) -> Result<(), String> {
        let url = self.session_endpoint(session_path, "keepalive");
        let (status, raw) = self.send_json(&url, &json!({}), "Send keepalive")?;
        if !(200..300).contains(&status) {
            return Err(api_error("Send keepalive", status, &raw));
        }
        Ok(())
    }

    /// Stops and tears down the session.
    pub fn stop_session(&self, session_path: &str) -> Result<(), String> {
        let url = self.session_endpoint(session_path, "");
        let (status, raw) = self.send_delete(&url, "Stop session")?;
        if !(200..300).contains(&status) {
            return Err(api_error("Stop session", status, &raw));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_candidate(
        candidate: &str,
        mid: Option<&str>,
        index: Option<u32>,
    ) -> IceCandidatePayload {
        IceCandidatePayload {
            candidate: candidate.to_string(),
            sdp_mid: mid.map(str::to_string),
            sdp_m_line_index: index,
        }
    }

    #[test]
    fn sdp_response_classifies_204_202_200_and_unknown() {
        let (exchange, diagnostics) = classify_sdp_response(204, "").unwrap();
        assert_eq!(exchange, Exchange::Pending);
        assert_eq!(diagnostics.status, 204);
        assert_eq!(diagnostics.shape, "empty");

        let (exchange, diagnostics) = classify_sdp_response(202, "").unwrap();
        assert_eq!(exchange, Exchange::Pending);
        assert_eq!(diagnostics.shape, "empty");

        let sdp = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n";
        let (exchange, diagnostics) = classify_sdp_response(202, sdp).unwrap();
        assert_eq!(exchange, Exchange::Ready(sdp.to_string()));
        assert_eq!(diagnostics.status, 202);
        assert_eq!(diagnostics.shape, "raw-sdp");

        let (exchange, diagnostics) = classify_sdp_response(200, "null").unwrap();
        assert_eq!(exchange, Exchange::Pending);
        assert_eq!(diagnostics.shape, "pending");

        let (exchange, diagnostics) = classify_sdp_response(200, "\"retry\"").unwrap();
        assert_eq!(exchange, Exchange::Pending);
        assert_eq!(diagnostics.shape, "pending");

        let (exchange, diagnostics) =
            classify_sdp_response(200, r#"{"exchangeResponse":"retry"}"#).unwrap();
        assert_eq!(exchange, Exchange::Pending);
        assert_eq!(diagnostics.shape, "pending");

        let (exchange, diagnostics) = classify_sdp_response(200, r#"{"unknown":"value"}"#).unwrap();
        assert_eq!(exchange, Exchange::Pending);
        assert_eq!(diagnostics.shape, "unknown-nonempty");

        let (exchange, diagnostics) = classify_sdp_response(200, "not-json").unwrap();
        assert_eq!(exchange, Exchange::Pending);
        assert_eq!(diagnostics.shape, "unknown-nonempty");
    }

    #[test]
    fn sdp_response_classifies_direct_and_wrapped_sdp_shapes() {
        let raw = "v=0\r\nraw answer\r\n";
        let (exchange, diagnostics) = classify_sdp_response(200, raw).unwrap();
        assert_eq!(exchange, Exchange::Ready(raw.to_string()));
        assert_eq!(diagnostics.shape, "raw-sdp");

        let json_string = serde_json::to_string(raw).unwrap();
        let (exchange, diagnostics) = classify_sdp_response(201, &json_string).unwrap();
        assert_eq!(exchange, Exchange::Ready(raw.to_string()));
        assert_eq!(diagnostics.shape, "json-sdp");

        let object = json!({ "sdp": raw });
        let (exchange, diagnostics) = classify_sdp_response(200, &object.to_string()).unwrap();
        assert_eq!(exchange, Exchange::Ready(raw.to_string()));
        assert_eq!(diagnostics.shape, "object-sdp");

        let stringified = json!({
            "exchangeResponse": "{\"sdp\":\"v=0\\r\\n\",\"sdpType\":\"answer\"}"
        });
        let (exchange, diagnostics) = classify_sdp_response(200, &stringified.to_string()).unwrap();
        assert_eq!(exchange, Exchange::Ready("v=0\r\n".to_string()));
        assert_eq!(diagnostics.shape, "exchange-object");

        let object_wrapped = json!({
            "exchangeResponse": { "sdp": "v=0 object", "sdpType": "answer" }
        });
        let (exchange, diagnostics) =
            classify_sdp_response(200, &object_wrapped.to_string()).unwrap();
        assert_eq!(exchange, Exchange::Ready("v=0 object".to_string()));
        assert_eq!(diagnostics.shape, "exchange-object");

        let string_wrapped = json!({ "exchangeResponse": raw });
        let (exchange, diagnostics) =
            classify_sdp_response(200, &string_wrapped.to_string()).unwrap();
        assert_eq!(exchange, Exchange::Ready(raw.to_string()));
        assert_eq!(diagnostics.shape, "exchange-sdp");

        let empty = json!({ "exchangeResponse": "" });
        let (exchange, diagnostics) = classify_sdp_response(200, &empty.to_string()).unwrap();
        assert_eq!(exchange, Exchange::Pending);
        assert_eq!(diagnostics.shape, "pending");

        let null_exchange = json!({ "exchangeResponse": null });
        let (exchange, diagnostics) =
            classify_sdp_response(200, &null_exchange.to_string()).unwrap();
        assert_eq!(exchange, Exchange::Pending);
        assert_eq!(diagnostics.shape, "pending");
    }

    #[test]
    fn sdp_explicit_server_error_is_sanitized() {
        for body in [
            json!({ "errorDetails": { "message": "top-secret-detail" } }),
            json!({ "error": "top-secret-error" }),
            json!({ "errorMessage": "top-secret-message" }),
            json!({ "status": "Error", "message": "top-secret-status" }),
            json!({ "exchangeResponse": "{\"error\":\"top-secret-inner\"}" }),
        ] {
            let err = classify_sdp_response(200, &body.to_string()).unwrap_err();
            assert!(err.starts_with("SDP server error (HTTP 200, shape="));
            assert!(!err.contains("top-secret"));
        }
        assert!(classify_sdp_response(200, r#"{"errorDetails":null}"#).is_ok());
        assert!(classify_sdp_response(200, r#"{"errorDetails":{}}"#).is_ok());
    }

    #[test]
    fn sdp_offer_payload_omits_request_id_and_keeps_configuration() {
        let payload = sdp_offer_payload("v=0 offer");
        assert!(payload.get("requestId").is_none());
        assert_eq!(
            payload.get("messageType").and_then(Value::as_str),
            Some("offer")
        );
        assert_eq!(
            payload.get("sdp").and_then(Value::as_str),
            Some("v=0 offer")
        );
        assert!(payload
            .pointer("/configuration/chatConfiguration")
            .is_some());
        assert_eq!(
            payload
                .pointer("/configuration/chat/maxVersion")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            payload
                .pointer("/configuration/control/maxVersion")
                .and_then(Value::as_u64),
            Some(3)
        );
        assert_eq!(
            payload
                .pointer("/configuration/input/minVersion")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            payload
                .pointer("/configuration/input/maxVersion")
                .and_then(Value::as_u64),
            Some(8)
        );
        assert_eq!(
            payload
                .pointer("/configuration/message/maxVersion")
                .and_then(Value::as_u64),
            Some(1)
        );
    }

    #[test]
    fn ice_response_parses_raw_and_stringified_candidates() {
        let raw = "candidate:1 1 udp 1 192.168.1.2 9002 typ host";
        let (exchange, diagnostics) = classify_ice_response(200, raw).unwrap();
        match exchange {
            Exchange::Ready(candidates) => {
                assert_eq!(candidates.len(), 1);
                assert_eq!(candidates[0].candidate, raw);
            }
            Exchange::Pending => panic!("expected raw candidate"),
        }
        assert_eq!(diagnostics.shape, "raw-candidate");

        let stringified_object = r#"{"candidate":"candidate:2 1 udp 1 192.168.1.3 9003 typ host","sdpMid":"1","sdpMLineIndex":"0"}"#;
        let response = json!({ "exchangeResponse": stringified_object });
        let (exchange, diagnostics) = classify_ice_response(200, &response.to_string()).unwrap();
        match exchange {
            Exchange::Ready(candidates) => {
                assert_eq!(candidates.len(), 1);
                assert_eq!(candidates[0].sdp_mid.as_deref(), Some("1"));
                assert_eq!(candidates[0].sdp_m_line_index, Some(0));
            }
            Exchange::Pending => panic!("expected stringified candidate object"),
        }
        assert_eq!(diagnostics.shape, "exchange-object");

        let encoded_array = json!({
            "exchangeResponse": "[{\"candidate\":\"candidate:1 1 udp 1 192.168.1.2 9002 typ host\",\"sdpMid\":\"0\",\"sdpMLineIndex\":0},{\"candidate\":\"a=end-of-candidates\"}]"
        });
        let (exchange, diagnostics) =
            classify_ice_response(200, &encoded_array.to_string()).unwrap();
        match exchange {
            Exchange::Ready(candidates) => {
                assert_eq!(candidates.len(), 2);
                assert_eq!(candidates[0].sdp_m_line_index, Some(0));
            }
            Exchange::Pending => panic!("expected encoded array"),
        }
        assert_eq!(diagnostics.shape, "exchange-array");
    }

    #[test]
    fn ice_response_supports_candidate_vs_candidates_and_string_index() {
        let singular_array = json!({
            "candidate": [
                { "candidate": "candidate:1 1 udp 1 192.168.1.2 9002 typ host", "sdpMid": "0", "sdpMLineIndex": "0" },
                { "candidate": "candidate:2 1 udp 1 192.168.1.3 9003 typ host", "sdpMid": "1", "sdpMLineIndex": null }
            ]
        });
        let (exchange, diagnostics) =
            classify_ice_response(200, &singular_array.to_string()).unwrap();
        match exchange {
            Exchange::Ready(candidates) => {
                assert_eq!(candidates.len(), 2);
                assert_eq!(candidates[0].sdp_m_line_index, Some(0));
                assert_eq!(candidates[1].sdp_m_line_index, None);
            }
            Exchange::Pending => panic!("expected candidate array"),
        }
        assert_eq!(diagnostics.shape, "candidate-array");

        let plural_array = json!({
            "candidates": [
                { "candidate": "candidate:3 1 udp 1 192.168.1.4 9004 typ host", "sdpMid": "0", "sdpMLineIndex": "2" }
            ]
        });
        let (exchange, diagnostics) =
            classify_ice_response(200, &plural_array.to_string()).unwrap();
        match exchange {
            Exchange::Ready(candidates) => {
                assert_eq!(candidates.len(), 1);
                assert_eq!(candidates[0].sdp_m_line_index, Some(2));
            }
            Exchange::Pending => panic!("expected candidates array"),
        }
        assert_eq!(diagnostics.shape, "candidates-array");

        let individual = json!({
            "candidate": "candidate:4 1 udp 1 192.168.1.5 9005 typ host",
            "sdpMid": "0",
            "sdpMLineIndex": "3"
        });
        let (exchange, diagnostics) = classify_ice_response(200, &individual.to_string()).unwrap();
        match exchange {
            Exchange::Ready(candidates) => {
                assert_eq!(candidates.len(), 1);
                assert_eq!(candidates[0].sdp_m_line_index, Some(3));
            }
            Exchange::Pending => panic!("expected individual candidate object"),
        }
        assert_eq!(diagnostics.shape, "candidate-object");

        for body in ["null", "\"\"", "\"retry\"", r#"{"exchangeResponse":null}"#] {
            let (exchange, _) = classify_ice_response(200, body).unwrap();
            assert_eq!(exchange, Exchange::Pending);
        }

        let (exchange, diagnostics) = classify_ice_response(204, "").unwrap();
        assert_eq!(exchange, Exchange::Pending);
        assert_eq!(diagnostics.shape, "empty");
    }

    #[test]
    fn decode_teredo_handles_full_and_compressed_addresses() {
        assert_eq!(
            decode_teredo("2001:0000:4136:E378:8000:63BF:3FFF:FDD2"),
            Some((
                Ipv4Addr::new(192, 0, 2, 45),
                Ipv4Addr::new(65, 54, 227, 120),
                40000
            ))
        );
        assert_eq!(
            decode_teredo("2001:0:4136:e378:8000:63bf:3fff:fdd2"),
            Some((
                Ipv4Addr::new(192, 0, 2, 45),
                Ipv4Addr::new(65, 54, 227, 120),
                40000
            ))
        );
        assert_eq!(
            decode_teredo("2001:0::"),
            Some((
                Ipv4Addr::new(255, 255, 255, 255),
                Ipv4Addr::new(0, 0, 0, 0),
                65535
            ))
        );
        assert_eq!(decode_teredo("not-an-ipv6-address"), None);
        assert_eq!(decode_teredo("fe80::1"), None);
    }

    #[test]
    fn prepare_remote_candidates_validates_and_rejects_unusable_candidates() {
        let candidates = vec![
            test_candidate("a=end-of-candidates", Some("0"), Some(0)),
            test_candidate(
                "candidate:9 1 UDP 1 192.168.1.9 9 typ host tcptype passive",
                Some("0"),
                Some(0),
            ),
            test_candidate("candidate:1 1 udp 1 192.168.1.10 0 typ host", None, None),
            test_candidate("candidate:2 1 udp 1 0.0.0.0 9002 typ host", None, None),
            test_candidate("candidate:3 1 udp 1 :: 9002 typ host", None, None),
            test_candidate("candidate:4 1 udp 1 192.168.1.11 9002 typ host", None, None),
        ];
        let prepared = prepare_remote_candidates(candidates, StreamKind::Home, false);
        assert_eq!(prepared.len(), 1);
        assert_eq!(
            prepared[0].candidate,
            "candidate:4 1 udp 1 192.168.1.11 9002 typ host"
        );
    }

    #[test]
    fn prepare_remote_candidates_home_expands_teredo_and_cloud_skips_it() {
        let candidates = vec![test_candidate(
            "candidate:842163049 1 udp 1677729535 2001:0000:4136:E378:8000:63BF:3FFF:FDD2 12345 typ srflx raddr 0.0.0.0 rport 0",
            Some("0"),
            Some(0),
        )];
        let home = prepare_remote_candidates(candidates.clone(), StreamKind::Home, true);
        assert_eq!(home.len(), 7);
        assert!(home
            .iter()
            .any(|candidate| candidate.candidate.contains("192.0.2.45 40000")));
        assert!(home
            .iter()
            .any(|candidate| candidate.candidate.contains("65.54.227.120 3074")));
        assert_eq!(home[0].candidate, candidates[0].candidate);

        let cloud = prepare_remote_candidates(candidates.clone(), StreamKind::Cloud, true);
        assert_eq!(cloud.len(), 1);
        assert_eq!(cloud[0].candidate, candidates[0].candidate);
    }

    #[test]
    fn prepare_remote_candidates_deduplicates_globally() {
        let candidates = vec![
            test_candidate("candidate:1 1 UDP 1 192.0.2.45 40000 typ host", None, None),
            test_candidate("candidate:2 1 udp 1 192.0.2.45 40000 typ host", None, None),
            test_candidate(
                "candidate:842163049 1 udp 1677729535 2001:0000:4136:E378:8000:63BF:3FFF:FDD2 12345 typ srflx",
                Some("0"),
                Some(0),
            ),
        ];
        let prepared = prepare_remote_candidates(candidates, StreamKind::Home, false);
        let mut keys = HashSet::new();
        for candidate in &prepared {
            let validated = validate_ice_candidate(&candidate.candidate).unwrap();
            assert!(keys.insert((validated.transport_upper, validated.ip, validated.port)));
        }
        let shared: Vec<_> = prepared
            .iter()
            .filter(|candidate| candidate.candidate.contains("192.0.2.45 40000"))
            .collect();
        assert_eq!(shared.len(), 1);
    }

    #[test]
    fn candidate_ordering_prefers_requested_family_stably() {
        let candidates = vec![
            test_candidate(
                "candidate:1 1 udp 1 192.168.1.2 9002 typ host",
                Some("0"),
                Some(0),
            ),
            test_candidate(
                "candidate:2 1 udp 1 2001:db8::1 9003 typ host",
                Some("0"),
                Some(0),
            ),
            test_candidate(
                "candidate:3 1 udp 1 192.168.1.3 9004 typ host",
                Some("0"),
                Some(0),
            ),
            test_candidate(
                "candidate:4 1 udp 1 2001:db8::2 9005 typ host",
                Some("0"),
                Some(0),
            ),
        ];
        let v4_first = prepare_remote_candidates(candidates.clone(), StreamKind::Cloud, false);
        let v4_candidates: Vec<_> = v4_first
            .iter()
            .map(|candidate| candidate.candidate.as_str())
            .collect();
        assert_eq!(
            v4_candidates,
            vec![
                "candidate:1 1 udp 1 192.168.1.2 9002 typ host",
                "candidate:3 1 udp 1 192.168.1.3 9004 typ host",
                "candidate:2 1 udp 1 2001:db8::1 9003 typ host",
                "candidate:4 1 udp 1 2001:db8::2 9005 typ host",
            ]
        );

        let v6_first = prepare_remote_candidates(candidates.clone(), StreamKind::Cloud, true);
        let v6_candidates: Vec<_> = v6_first
            .iter()
            .map(|candidate| candidate.candidate.as_str())
            .collect();
        assert_eq!(
            v6_candidates,
            vec![
                "candidate:2 1 udp 1 2001:db8::1 9003 typ host",
                "candidate:4 1 udp 1 2001:db8::2 9005 typ host",
                "candidate:1 1 udp 1 192.168.1.2 9002 typ host",
                "candidate:3 1 udp 1 192.168.1.3 9004 typ host",
            ]
        );

        let local_v6 = order_local_candidates(candidates.clone(), true);
        assert_eq!(
            local_v6
                .iter()
                .map(|candidate| candidate.candidate.as_str())
                .collect::<Vec<_>>(),
            v6_candidates
        );
        let local_v4 = order_local_candidates(candidates, false);
        assert_eq!(
            local_v4
                .iter()
                .map(|candidate| candidate.candidate.as_str())
                .collect::<Vec<_>>(),
            v4_candidates
        );
    }

    #[test]
    fn catalog_pagination_handles_repeated_cursors_and_two_page_dedup() {
        let mut repeated = CatalogPagination::new(
            "https://cloud.gssv-play-prod.xboxlive.com/v2/titles?mr=100",
            "https://cloud.gssv-play-prod.xboxlive.com",
        )
        .unwrap();
        let first = repeated.next_page_url().unwrap();
        assert!(first.contains("/v2/titles"));
        let page = parse_cloud_titles_page(
            &json!({
                "results": [{ "titleId": "A", "details": { "name": "Alpha" } }],
                "continuationToken": "same-token"
            })
            .to_string(),
        )
        .unwrap();
        let next = repeated.apply_page(page).unwrap();
        assert!(next.contains("continuationToken=same-token"));
        assert_eq!(repeated.next_page_url().as_deref(), Some(next.as_str()));
        let repeated_page = parse_cloud_titles_page(
            &json!({
                "results": [{ "titleId": "A", "details": { "name": "Alpha" } }],
                "continuationToken": "same-token"
            })
            .to_string(),
        )
        .unwrap();
        assert!(repeated.apply_page(repeated_page).is_none());
        assert!(repeated.next_page_url().is_none());

        let mut dedup = CatalogPagination::new(
            "https://cloud.gssv-play-prod.xboxlive.com/v2/titles?mr=100",
            "https://cloud.gssv-play-prod.xboxlive.com",
        )
        .unwrap();
        let _ = dedup.next_page_url().unwrap();
        let page_one = parse_cloud_titles_page(
            &json!({
                "results": [
                    { "titleId": "A", "details": { "name": "Alpha" } },
                    { "titleId": "B", "details": { "name": "Beta" } }
                ],
                "continuationToken": "page-2"
            })
            .to_string(),
        )
        .unwrap();
        assert!(dedup.apply_page(page_one).is_some());
        assert!(dedup.next_page_url().is_some());
        let page_two = parse_cloud_titles_page(
            &json!({
                "results": [
                    { "titleId": "A", "details": { "name": "Alpha" } },
                    { "titleId": "C", "details": { "name": "Gamma" } }
                ]
            })
            .to_string(),
        )
        .unwrap();
        assert!(dedup.apply_page(page_two).is_none());
        let ids: Vec<_> = dedup
            .titles
            .iter()
            .map(|title| title.title_id.as_str())
            .collect();
        assert_eq!(ids, vec!["A", "B", "C"]);
    }

    #[test]
    fn public_lists_complete_the_account_catalog() {
        let list = json!([
            { "siglId": "list", "title": "Stream for free" },
            { "id": "bt5p2x999vh2" },
            { "id": "KNOWN" },
            { "id": "PAID" }
        ]);
        let titles = |value: Value| parse_cloud_titles_page(&value.to_string()).unwrap().titles;
        let mut catalog = titles(json!({ "results": [
            { "titleId": "HALO", "details": { "productId": "known", "hasEntitlement": true } }
        ]}));
        // The same product can be in more than one list.
        let mut listed = parse_cloud_list(&list);
        listed.extend(parse_cloud_list(&list));
        let missing = missing_products(&catalog, listed);
        assert_eq!(missing, ["BT5P2X999VH2", "PAID"]);

        let found = titles(json!({ "results": [
            { "titleId": "FORTNITE", "details": {
                "productId": "BT5P2X999VH2", "hasEntitlement": false, "isFreeInStore": true } },
            { "titleId": "PAIDGAME", "details": { "productId": "PAID", "hasEntitlement": false } },
            { "titleId": "HALO", "details": { "productId": "OTHER", "hasEntitlement": true } }
        ]}));
        add_playable_titles(&mut catalog, found);
        let ids: Vec<_> = catalog
            .iter()
            .map(|title| title.title_id.as_str())
            .collect();
        assert_eq!(ids, ["HALO", "FORTNITE"]);
        assert!(catalog[1].has_entitlement);
    }

    #[test]
    fn catalog_pagination_respects_max_pages() {
        let mut pagination = CatalogPagination::new(
            "https://cloud.gssv-play-prod.xboxlive.com/v2/titles?mr=100",
            "https://cloud.gssv-play-prod.xboxlive.com",
        )
        .unwrap();
        let mut fetched = 0usize;
        while pagination.next_page_url().is_some() {
            fetched += 1;
            let page = CatalogPage {
                titles: Vec::new(),
                continuation_token: Some(format!("token-{fetched}")),
                continuation_uri: None,
            };
            pagination.apply_page(page);
        }
        assert_eq!(fetched, MAX_CATALOG_PAGES);
        assert!(pagination.truncated);
    }

    #[test]
    fn catalog_pagination_rejects_cross_origin_continuation_uri() {
        let mut pagination = CatalogPagination::new(
            "https://cloud.gssv-play-prod.xboxlive.com/v2/titles?mr=100",
            "https://cloud.gssv-play-prod.xboxlive.com",
        )
        .unwrap();
        let _ = pagination.next_page_url().unwrap();
        let page = CatalogPage {
            titles: Vec::new(),
            continuation_token: None,
            continuation_uri: Some("https://evil.example.com/v2/titles".to_string()),
        };
        assert!(pagination.apply_page(page).is_none());

        let mut same_origin = CatalogPagination::new(
            "https://cloud.gssv-play-prod.xboxlive.com/v2/titles?mr=100",
            "https://cloud.gssv-play-prod.xboxlive.com",
        )
        .unwrap();
        let _ = same_origin.next_page_url().unwrap();
        let page = CatalogPage {
            titles: Vec::new(),
            continuation_token: None,
            continuation_uri: Some("/v2/titles?mr=100&continuationToken=next".to_string()),
        };
        let next = same_origin.apply_page(page).unwrap();
        assert!(next.starts_with("https://cloud.gssv-play-prod.xboxlive.com/v2/titles"));
        assert!(next.contains("continuationToken=next"));
    }

    #[test]
    fn catalog_metadata_ranks_localized_poster_above_top_level_logo() {
        let product = json!({
            "ProductTitle": "Game",
            "Images": [
                {
                    "Uri": "https://store-images.s-microsoft.com/logo.png",
                    "ImagePurpose": "Logo"
                }
            ],
            "LocalizedProperties": [
                {
                    "Images": [
                        {
                            "Uri": "https://store-images.s-microsoft.com/poster.png",
                            "ImagePurpose": "Poster"
                        }
                    ]
                }
            ]
        });
        let metadata = catalog_metadata_from_product(&product).unwrap();
        assert_eq!(metadata.artwork_kind, ArtworkKind::Poster);
        assert_eq!(
            metadata.box_art_url.as_deref(),
            Some("https://store-images.s-microsoft.com/poster.png?w=300&h=450&q=85&mode=crop")
        );
        assert_eq!(metadata.alternate_art_url, None);
    }

    #[test]
    fn catalog_artwork_ranking_uses_ratio_and_sets_alternate() {
        let product = json!({
            "ProductTitle": "Game",
            "Images": [
                {
                    "Uri": "https://store-images.s-microsoft.com/shot.png",
                    "ImagePurpose": "Screenshot"
                },
                {
                    "Uri": "https://store-images.s-microsoft.com/portrait.png",
                    "Width": 600,
                    "Height": 900
                }
            ],
            "Image_Tile": {
                "URL": "https://store-images.s-microsoft.com/tile.png"
            }
        });
        let metadata = catalog_metadata_from_product(&product).unwrap();
        assert_eq!(metadata.artwork_kind, ArtworkKind::Poster);
        assert_eq!(
            metadata.box_art_url.as_deref(),
            Some("https://store-images.s-microsoft.com/portrait.png?w=300&h=450&q=85&mode=crop")
        );
        assert_eq!(
            metadata.alternate_art_url.as_deref(),
            Some("https://store-images.s-microsoft.com/tile.png?w=300&h=300&q=85&mode=scale")
        );

        let poster_plus_tile = json!({
            "ProductTitle": "Game",
            "Image_Poster": { "URL": "https://store-images.s-microsoft.com/poster.png" },
            "Image_Tile": { "URL": "https://store-images.s-microsoft.com/tile.png" }
        });
        let metadata = catalog_metadata_from_product(&poster_plus_tile).unwrap();
        assert_eq!(metadata.artwork_kind, ArtworkKind::Poster);
        assert_eq!(
            metadata.alternate_art_url.as_deref(),
            Some("https://store-images.s-microsoft.com/tile.png?w=300&h=300&q=85&mode=scale")
        );
    }

    #[test]
    fn optimize_store_image_url_handles_signed_queries_and_sizing() {
        assert_eq!(
            optimize_store_image_url(
                "//store-images.s-microsoft.com/image/apps.123",
                ArtworkKind::Poster
            ),
            "https://store-images.s-microsoft.com/image/apps.123?w=300&h=450&q=85&mode=crop"
        );
        assert_eq!(
            optimize_store_image_url(
                "https://store-images.s-microsoft.com/image/apps.123",
                ArtworkKind::Tile
            ),
            "https://store-images.s-microsoft.com/image/apps.123?w=300&h=300&q=85&mode=scale"
        );
        assert_eq!(
            optimize_store_image_url(
                "https://store-images.s-microsoft.com/image/apps.123",
                ArtworkKind::Unknown
            ),
            "https://store-images.s-microsoft.com/image/apps.123?w=300&q=85&mode=scale"
        );
        assert_eq!(
            optimize_store_image_url(
                "https://store-images.s-microsoft.com/image/apps.123?foo=bar&w=100&h=100&q=10&mode=crop",
                ArtworkKind::Poster
            ),
            "https://store-images.s-microsoft.com/image/apps.123?foo=bar&w=300&h=450&q=85&mode=crop"
        );
        let signed = "https://store-images.s-microsoft.com/image/apps.123?w=100&sig=abc";
        assert_eq!(
            optimize_store_image_url(signed, ArtworkKind::Poster),
            signed
        );
        let signed_sv = "https://store-images.s-microsoft.com/image/apps.123?sv=1&se=2";
        assert_eq!(
            optimize_store_image_url(signed_sv, ArtworkKind::Tile),
            signed_sv
        );
        assert_eq!(
            optimize_store_image_url("//store-images.example.com/poster", ArtworkKind::Poster),
            "https://store-images.example.com/poster"
        );
        assert_eq!(
            optimize_store_image_url(
                "https://store-images.example.com/poster?x=1",
                ArtworkKind::Tile
            ),
            "https://store-images.example.com/poster?x=1"
        );
    }

    #[test]
    fn game_pass_metadata_is_only_true_when_programs_match() {
        let true_product = json!({
            "ProductTitle": "Game",
            "XCloudOfferings": [{ "Program": "GPULTIMATE" }]
        });
        assert_eq!(extract_game_pass_flag(&true_product), Some(true));
        let programs = json!({ "Programs": ["GAMEPASS"] });
        assert_eq!(extract_game_pass_flag(&programs), Some(true));
        let no_gp = json!({ "Programs": ["GOLD"] });
        assert_eq!(extract_game_pass_flag(&no_gp), Some(false));
        let missing = json!({ "ProductTitle": "Game" });
        assert_eq!(extract_game_pass_flag(&missing), None);

        let metadata = catalog_metadata_from_product(&json!({
            "ProductTitle": "Game",
            "Programs": ["GPULTIMATE"]
        }))
        .unwrap();
        assert_eq!(metadata.game_pass, Some(true));
        let missing_metadata = catalog_metadata_from_product(&json!({
            "ProductTitle": "Game"
        }))
        .unwrap();
        assert_eq!(missing_metadata.game_pass, None);
    }

    #[test]
    fn device_info_header_switches_os_name() {
        let windows: Value = serde_json::from_str(&build_device_info_header(true)).unwrap();
        assert_eq!(
            windows.pointer("/dev/os/name").and_then(Value::as_str),
            Some("windows")
        );
        assert_eq!(
            windows
                .pointer("/appInfo/env/clientAppId")
                .and_then(Value::as_str),
            Some("www.xbox.com")
        );
        assert_eq!(
            windows
                .pointer("/dev/displayInfo/dimensions/widthInPixels")
                .and_then(Value::as_u64),
            Some(1920)
        );
        assert_eq!(
            windows
                .pointer("/dev/displayInfo/dimensions/heightInPixels")
                .and_then(Value::as_u64),
            Some(1080)
        );

        let android: Value = serde_json::from_str(&build_device_info_header(false)).unwrap();
        assert_eq!(
            android.pointer("/dev/os/name").and_then(Value::as_str),
            Some("android")
        );
    }

    #[test]
    fn start_session_body_and_header_agree_on_os() {
        for force_1080p in [true, false] {
            let client = XboxApiClient::new(
                "https://example.invalid".to_string(),
                "token".to_string(),
                "en-US".to_string(),
                force_1080p,
            );
            let body = client.start_session_payload(StreamKind::Cloud, "title");
            let header: Value =
                serde_json::from_str(&build_device_info_header(force_1080p)).unwrap();
            assert_eq!(
                body.pointer("/settings/osName").and_then(Value::as_str),
                header.pointer("/dev/os/name").and_then(Value::as_str)
            );
        }
    }

    #[test]
    fn session_error_code_exposes_only_safe_codes() {
        let response = |details: Option<Value>| SessionStateResponse {
            state: Some("Failed".to_string()),
            error_details: details,
            transfer_uri: None,
        };
        assert_eq!(
            session_error_code(&response(Some(json!({
                "code": "WaitingForServerToRegisterError",
                "message": "private text"
            })))),
            Some("WaitingForServerToRegisterError".to_string())
        );
        assert_eq!(session_error_code(&response(None)), None);
        assert_eq!(session_error_code(&response(Some(Value::Null))), None);
        assert_eq!(
            session_error_code(&response(Some(json!({ "message": "only text" })))),
            None
        );
    }

    #[test]
    fn a_new_session_needs_only_its_address() {
        let parse = |value: Value| parse_start_session(&value.to_string(), "cloud");
        let full = parse(json!({
            "sessionId": "abc", "sessionPath": "v5/sessions/cloud/abc", "state": "Provisioning"
        }));
        assert_eq!(full.unwrap().state, "Provisioning");
        let bare = parse(json!({ "sessionPath": "v5/sessions/cloud/abc", "state": null }));
        assert_eq!(
            bare,
            Ok(StartSessionResponse {
                session_path: "v5/sessions/cloud/abc".to_string(),
                state: String::new(),
            })
        );
        let id_only = parse(json!({ "sessionId": "abc", "sessionPath": null }));
        assert_eq!(id_only.unwrap().session_path, "v5/sessions/cloud/abc");
    }

    #[test]
    fn an_answer_without_a_session_is_described_without_values() {
        let parse = |value: Value| parse_start_session(&value.to_string(), "cloud").unwrap_err();
        assert_eq!(
            parse(json!({ "errorDetails": { "code": "NoCapacity", "message": "private" } })),
            "NoCapacity"
        );
        assert_eq!(
            parse(json!({ "ticket": "private", "queue": 3 })),
            "no session in the answer, only [queue ticket]"
        );
        assert_eq!(
            parse_start_session(" ", "cloud").unwrap_err(),
            "empty answer"
        );
        assert!(parse_start_session("<html>", "cloud").is_err());
    }

    #[test]
    fn a_moved_session_is_followed_only_inside_xbox_live() {
        assert_eq!(
            xbox_origin("https://eus2.core.gssv-play-prod.xboxlive.com/v5/").as_deref(),
            Some("https://eus2.core.gssv-play-prod.xboxlive.com")
        );
        assert_eq!(xbox_origin("http://eus2.gssv-play-prod.xboxlive.com"), None);
        assert_eq!(xbox_origin("https://xboxlive.com.example.org"), None);
        assert_eq!(xbox_origin("https://evilxboxlive.com"), None);
        assert_eq!(xbox_origin(""), None);

        let client = XboxApiClient::new(
            "https://a.xboxlive.com".to_string(),
            String::new(),
            "es-ES".to_string(),
            false,
        );
        let path = "/v5/sessions/cloud/abc/";
        assert_eq!(
            client.session_endpoint(path, "state"),
            "https://a.xboxlive.com/v5/sessions/cloud/abc/state"
        );
        *client.session_host.lock().unwrap() = xbox_origin("https://b.xboxlive.com");
        assert_eq!(
            client.clone().session_endpoint(path, ""),
            "https://b.xboxlive.com/v5/sessions/cloud/abc"
        );
    }

    #[test]
    fn a_session_starts_with_the_shortest_answers() {
        use std::io::{BufRead, BufReader, Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", server.local_addr().unwrap());
        let serve = std::thread::spawn(move || {
            let answers = [
                r#"{"sessionPath":"v5/sessions/cloud/abc"}"#,
                r#"{"state":null}"#,
                r#"{"sessionPath":"https://example.org/v5/sessions/cloud/abc"}"#,
                "",
            ];
            answers.map(|body| {
                let (mut peer, _) = server.accept().unwrap();
                let mut reader = BufReader::new(peer.try_clone().unwrap());
                let mut head = Vec::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let line = line.trim().to_string();
                    if line.is_empty() {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    head.push(line);
                }
                reader.read_exact(&mut vec![0; length]).unwrap();
                write!(
                    peer,
                    "HTTP/1.1 202 Accepted\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                head.remove(0)
            })
        });
        let client = XboxApiClient::new(address, String::new(), "es-ES".to_string(), false);
        let session = client.start_session(StreamKind::Cloud, "FORTNITE").unwrap();
        let state = client.get_session_state(&session.session_path).unwrap();
        assert_eq!(state.state, None);
        let outside = client.start_session(StreamKind::Cloud, "FORTNITE");
        assert_eq!(
            outside.unwrap_err(),
            "Start session failed (HTTP 202): the session is outside Xbox Live"
        );
        let empty = client.start_session(StreamKind::Cloud, "FORTNITE");
        assert_eq!(
            empty.unwrap_err(),
            "Start session failed (HTTP 202): empty answer"
        );
        let asked = serve.join().unwrap();
        assert_eq!(asked[0], "POST /v5/sessions/cloud/play HTTP/1.1");
        assert_eq!(asked[1], "GET /v5/sessions/cloud/abc/state HTTP/1.1");
    }

    #[test]
    fn normalize_session_path_trims_outer_slashes() {
        assert_eq!(
            normalize_session_path("/v5/sessions/cloud/abc/"),
            "v5/sessions/cloud/abc"
        );
        assert_eq!(
            normalize_session_path("v5/sessions/home/abc"),
            "v5/sessions/home/abc"
        );
        assert_eq!(normalize_session_path("///"), "");
    }

    #[test]
    fn parse_catalog_products_supports_map_and_array_shapes() {
        let map_response = json!({
            "Products": {
                "9NBLGGH537BL": {
                    "ProductTitle": "Minecraft",
                    "Image_Poster": { "URL": "//store-images.example.com/poster" }
                }
            }
        });
        let map = parse_catalog_products(&map_response);
        let minecraft = map.get("9NBLGGH537BL").unwrap();
        assert_eq!(minecraft.name, "Minecraft");
        assert_eq!(
            minecraft.box_art_url.as_deref(),
            Some("https://store-images.example.com/poster")
        );

        let array_response = json!({
            "Products": [
                {
                    "ProductId": "9ABC",
                    "ProductTitle": "Forza",
                    "ImageUrl": "//store-images.example.com/box"
                }
            ]
        });
        let array = parse_catalog_products(&array_response);
        let forza = array.get("9ABC").unwrap();
        assert_eq!(forza.name, "Forza");
        assert_eq!(
            forza.box_art_url.as_deref(),
            Some("https://store-images.example.com/box")
        );
    }

    #[test]
    fn parse_catalog_products_normalizes_keys_uppercase() {
        let map_response = json!({
            "Products": {
                "9nblggh537bl": {
                    "ProductTitle": "Minecraft"
                }
            }
        });
        let map = parse_catalog_products(&map_response);
        assert!(map.contains_key("9NBLGGH537BL"));
    }

    #[test]
    fn sdp_and_ice_ignore_null_or_empty_error_details_objects() {
        let sdp_null = r#"{"exchangeResponse":"{\"sdpType\":\"answer\",\"sdp\":\"v=0\\r\\n\",\"status\":\"success\"}","errorDetails":{"code":null,"message":null}}"#;
        let (exchange, diag) = classify_sdp_response(200, sdp_null).unwrap();
        assert_eq!(exchange, Exchange::Ready("v=0\r\n".to_string()));
        assert_eq!(diag.shape, "exchange-object");

        let sdp_empty = r#"{"exchangeResponse":"{\"sdp\":\"v=0\\r\\n\"}","errorDetails":{"code":"","message":""}}"#;
        let (exchange, diag) = classify_sdp_response(200, sdp_empty).unwrap();
        assert_eq!(exchange, Exchange::Ready("v=0\r\n".to_string()));
        assert_eq!(diag.shape, "exchange-object");

        let ice_null = r#"{"exchangeResponse":"[{\"candidate\":\"a=candidate:1 1 UDP 100 192.0.2.1 5000 typ host\",\"sdpMid\":\"0\",\"sdpMLineIndex\":\"0\"}]","errorDetails":{"code":null,"message":null}}"#;
        let (exchange, diag) = classify_ice_response(200, ice_null).unwrap();
        match exchange {
            Exchange::Ready(candidates) => assert_eq!(candidates.len(), 1),
            Exchange::Pending => panic!("expected ICE candidates"),
        }
        assert_eq!(diag.shape, "exchange-array");

        let real_error = r#"{"errorDetails":{"code":"OfferRejected","message":"raw detail must stay hidden"},"exchangeResponse":null}"#;
        let err = classify_sdp_response(200, real_error).unwrap_err();
        assert!(err.contains("OfferRejected"), "unexpected error: {err}");
        assert!(!err.contains("raw detail"), "leaked raw detail: {err}");
    }

    #[test]
    fn sdp_answer_wins_over_nonempty_error_details() {
        for body in [
            json!({
                "exchangeResponse": "{\"sdp\":\"v=0\\r\\n\"}",
                "errorDetails": { "code": "Warning" }
            }),
            json!({ "sdp": "v=0\r\n", "errorDetails": { "code": "Warning" } }),
        ] {
            let (exchange, _) = classify_sdp_response(200, &body.to_string()).unwrap();
            assert_eq!(exchange, Exchange::Ready("v=0\r\n".to_string()));
        }
    }

    #[test]
    fn ice_candidates_win_over_nonempty_error_details() {
        let candidate = "candidate:1 1 udp 1 192.168.1.2 9002 typ host";
        for body in [
            json!({ "candidate": candidate, "errorDetails": { "code": "Warning" } }),
            json!({ "exchangeResponse": [candidate], "error": "Warning" }),
            json!({ "exchangeResponse": { "candidates": [candidate], "error": "Warning" } }),
        ] {
            let (exchange, _) = classify_ice_response(200, &body.to_string()).unwrap();
            match exchange {
                Exchange::Ready(candidates) => assert_eq!(candidates.len(), 1),
                Exchange::Pending => panic!("expected ICE candidates"),
            }
        }
    }

    #[test]
    fn exchange_object_requires_v0_sdp() {
        let body = json!({ "exchangeResponse": { "sdp": "not an answer" } });
        let (exchange, diagnostics) = classify_sdp_response(200, &body.to_string()).unwrap();
        assert_eq!(exchange, Exchange::Pending);
        assert_eq!(diagnostics.shape, "unknown-nonempty");
    }

    #[test]
    fn error_code_is_read_from_stringified_exchange() {
        let body = json!({
            "exchangeResponse": "{\"errorDetails\":{\"code\":\"InnerRejected\"}}"
        });
        let err = classify_sdp_response(200, &body.to_string()).unwrap_err();
        assert!(
            err.contains("code=InnerRejected"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn numeric_error_code_is_accepted() {
        let body = json!({ "errorDetails": { "code": 1042 } });
        let err = classify_sdp_response(200, &body.to_string()).unwrap_err();
        assert!(err.contains("code=1042"), "unexpected error: {err}");
    }

    #[test]
    fn failed_status_without_payload_is_server_error() {
        for status in ["failed", "Failure", "ERROR"] {
            let body = json!({ "status": status }).to_string();
            assert!(classify_sdp_response(200, &body).is_err());
            assert!(classify_ice_response(200, &body).is_err());
        }
    }

    #[test]
    fn title_details_prefer_the_studio_and_clean_the_text() {
        let value = json!({ "Products": { "9ABC": {
            "DeveloperName": "",
            "PublisherName": "Xbox Game Studios | Other",
            "LocalizedCategories": ["Shooter", "Action"],
            "ProductDescriptionShort": "Two\r\n\r\nlines ",
            "Image_Hero": { "URL": "//store-images.s-microsoft.com/image/hero" }
        }}});
        let details = parse_title_details(&value, "9abc").expect("details");
        assert_eq!(details.studio, "Xbox Game Studios");
        assert_eq!(details.category, "Shooter");
        assert_eq!(details.description, "Two lines");
        assert_eq!(
            details.hero_url.as_deref(),
            Some("https://store-images.s-microsoft.com/image/hero?w=1600&h=900&q=80&mode=scale")
        );
        assert!(parse_title_details(&value, "other").is_none());
        let bare = json!({ "Products": { "9ABC": {} } });
        assert_eq!(
            parse_title_details(&bare, "9ABC"),
            Some(TitleDetails::default())
        );
    }
}
