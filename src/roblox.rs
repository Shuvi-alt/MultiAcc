use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use reqwest::blocking::Client;
use reqwest::header::{
    ACCEPT, ACCEPT_LANGUAGE, CONTENT_TYPE, COOKIE, HeaderMap, HeaderValue, ORIGIN, REFERER,
};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

use crate::downloader;
use crate::limits::{self, ResourceLimits};
use crate::storage::{self, ClientSelection};

const AUTHENTICATED_USER_URL: &str = "https://users.roblox.com/v1/users/authenticated";
const AUTH_TICKET_URL: &str = "https://auth.roblox.com/v1/authentication-ticket";
const PRESENCE_USERS_URL: &str = "https://presence.roblox.com/v1/presence/users";
const AVATAR_HEADSHOT_URL: &str = "https://thumbnails.roblox.com/v1/users/avatar-headshot";
const RESOLVE_SHARE_LINK_URL: &str = "https://apis.roblox.com/sharelinks/v1/resolve-link";
const MODERATION_NOT_APPROVED_URL: &str = "https://usermoderation.roblox.com/v1/not-approved";
const PLACE_LAUNCHER_BASE: &str = "https://www.roblox.com/Game/PlaceLauncher.ashx?";
pub(crate) const ROBLOX_ORIGIN: &str = "https://www.roblox.com";
pub(crate) const ROBLOX_REFERER: &str = "https://www.roblox.com/";
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const MAX_AVATAR_PNG_BYTES: usize = 5 * 1024 * 1024;
const SHARE_LINK_HTTP_TIMEOUT: Duration = Duration::from_secs(15);

pub const CHALLENGE_ERROR_MSG: &str = "Human check / verification required (Account locked). Unlock it in your browser and refresh the cookie.";
pub const SESSION_EXPIRED_ERROR_MSG: &str = "Session expired or human check required.";

#[derive(Debug, Clone)]
pub struct ValidatedUser {
    pub user_id: u64,
    pub username: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchTarget {
    pub place_id: u64,
    pub private_server_link_code: Option<String>,
    pub game_instance_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedTarget {
    Direct(LaunchTarget),
    ShareLink { code: String, link_type: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresenceStatus {
    Offline,
    Online,
    InGame,
    Studio,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModerationStatus {
    Unknown,
    AllGood,
    Warning { reason: Option<String> },
    Banned { reason: Option<String> },
    TermsPending,
    CheckRequired,
}

#[derive(Debug)]
pub struct LaunchOutcome {
    pub child: Option<std::process::Child>,
    pub limit_warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedClient {
    Custom(PathBuf),
    Portable { version: String, path: PathBuf },
    Auto { label: &'static str, path: PathBuf },
    UriFallback,
}

#[derive(Deserialize)]
struct AuthenticatedUserResponse {
    id: u64,
    name: String,
    #[serde(rename = "displayName")]
    display_name: String,
}

#[derive(Serialize)]
struct PresenceRequest<'a> {
    #[serde(rename = "userIds")]
    user_ids: &'a [u64],
}

#[derive(Deserialize)]
struct PresenceResponse {
    #[serde(rename = "userPresences")]
    user_presences: Vec<UserPresenceEntry>,
}

#[derive(Deserialize)]
struct UserPresenceEntry {
    #[serde(rename = "userId")]
    user_id: u64,
    #[serde(rename = "userPresenceType")]
    user_presence_type: u8,
}

#[derive(Deserialize)]
struct ThumbnailResponse {
    data: Vec<ThumbnailEntry>,
}

#[derive(Deserialize)]
struct ThumbnailEntry {
    #[serde(rename = "targetId")]
    target_id: u64,
    state: String,
    #[serde(rename = "imageUrl")]
    image_url: Option<String>,
}

#[derive(Serialize)]
struct ResolveShareLinkRequest<'a> {
    #[serde(rename = "linkId")]
    link_id: &'a str,
    #[serde(rename = "linkType")]
    link_type: &'a str,
}

#[derive(Deserialize)]
struct ResolveShareLinkResponse {
    #[serde(rename = "privateServerInviteData")]
    private_server_invite_data: Option<PrivateServerInviteData>,
    #[serde(rename = "experienceInviteData")]
    experience_invite_data: Option<ExperienceInviteData>,
}

#[derive(Deserialize)]
struct PrivateServerInviteData {
    status: Option<String>,
    #[serde(rename = "placeId")]
    place_id: Option<u64>,
    #[serde(rename = "linkCode")]
    link_code: Option<String>,
    #[serde(rename = "privateServerLinkCode")]
    private_server_link_code: Option<String>,
}

#[derive(Deserialize)]
struct ExperienceInviteData {
    status: Option<String>,
    #[serde(rename = "placeId")]
    place_id: Option<u64>,
    #[serde(rename = "instanceId")]
    instance_id: Option<String>,
    #[serde(rename = "gameInstanceId")]
    game_instance_id: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct NotApprovedResponse {
    #[serde(rename = "punishmentId")]
    punishment_id: Option<u64>,
    #[serde(rename = "punishmentTypeDescription")]
    punishment_type_description: Option<String>,
    #[serde(rename = "type")]
    punishment_type: Option<String>,
    #[serde(rename = "messageToUser")]
    message_to_user: Option<String>,
    reason: Option<String>,
    #[serde(rename = "isTermsAgreementRequired")]
    is_terms_agreement_required: Option<bool>,
    #[serde(rename = "badUtterances")]
    bad_utterances: Option<Vec<BadUtterance>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BadUtterance {
    #[serde(rename = "abuseType")]
    abuse_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AuthResponseAction {
    Proceed,
    RetryWithCsrf(HeaderValue),
    Abort(String),
}

pub fn is_session_or_challenge_error(err: &str) -> bool {
    err == CHALLENGE_ERROR_MSG
        || err == SESSION_EXPIRED_ERROR_MSG
        || err.contains("Human check")
        || err.contains("Account locked")
        || err.contains("Session expired")
        || err.contains("Invalid or expired")
        || err.contains("401")
}

fn has_challenge_header(headers: &HeaderMap) -> bool {
    headers
        .get("rblx-challenge-id")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| !v.trim().is_empty())
        || headers
            .get("rblx-challenge-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| !v.trim().is_empty())
}

pub(crate) fn inspect_response_headers(
    status: StatusCode,
    headers: &HeaderMap,
    allow_csrf_retry: bool,
) -> AuthResponseAction {
    if has_challenge_header(headers) {
        return AuthResponseAction::Abort(CHALLENGE_ERROR_MSG.to_string());
    }
    if status == StatusCode::UNAUTHORIZED {
        return AuthResponseAction::Abort(SESSION_EXPIRED_ERROR_MSG.to_string());
    }
    if allow_csrf_retry
        && status == StatusCode::FORBIDDEN
        && let Some(csrf_token) = headers
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .and_then(|v| HeaderValue::from_str(v).ok())
    {
        return AuthResponseAction::RetryWithCsrf(csrf_token);
    }
    AuthResponseAction::Proceed
}

pub(crate) fn build_http_client() -> Result<Client, String> {
    let mut default_headers = HeaderMap::new();
    default_headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/json, text/plain, */*"),
    );
    default_headers.insert(
        ACCEPT_LANGUAGE,
        HeaderValue::from_static("en-US,en;q=0.9"),
    );

    Client::builder()
        .user_agent(BROWSER_USER_AGENT)
        .default_headers(default_headers)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .redirect(Policy::none())
        .build()
        .map_err(|_| "Failed to initialize HTTP client.".to_string())
}

pub(crate) fn build_cookie_header(cookie: &str) -> Result<HeaderValue, String> {
    let trimmed = cookie.trim();
    if trimmed.is_empty() {
        return Err("Cookie cannot be empty.".to_string());
    }
    HeaderValue::from_str(&format!(".ROBLOSECURITY={trimmed}"))
        .map_err(|_| "Cookie contains invalid characters.".to_string())
}

pub(crate) fn map_network_error(err: &reqwest::Error, host: &str) -> String {
    if err.is_timeout() {
        "Request to Roblox timed out.".to_string()
    } else if err.is_connect() {
        format!("Failed to connect to {host}.")
    } else {
        "Network request to Roblox failed.".to_string()
    }
}

pub fn validate_cookie(cookie: &str) -> Result<ValidatedUser, String> {
    let header_value = build_cookie_header(cookie)?;
    let client = build_http_client()?;

    let response = client
        .get(AUTHENTICATED_USER_URL)
        .header(COOKIE, header_value)
        .send()
        .map_err(|err| map_network_error(&err, "users.roblox.com"))?;

    if let AuthResponseAction::Abort(msg) =
        inspect_response_headers(response.status(), response.headers(), false)
    {
        return Err(msg);
    }

    match response.status() {
        StatusCode::OK => {
            let user: AuthenticatedUserResponse = response
                .json()
                .map_err(|_| "Unexpected response format from Roblox.".to_string())?;
            Ok(ValidatedUser {
                user_id: user.id,
                username: user.name,
                display_name: user.display_name,
            })
        }
        StatusCode::TOO_MANY_REQUESTS => {
            Err("Roblox rate-limited this request. Wait a moment and try again.".to_string())
        }
        status => Err(format!("Roblox returned HTTP {}.", status.as_u16())),
    }
}

pub fn check_moderation(cookie: &str) -> Result<ModerationStatus, String> {
    let cookie_header = build_cookie_header(cookie)?;
    let client = build_http_client()?;

    let response = client
        .get(MODERATION_NOT_APPROVED_URL)
        .header(COOKIE, cookie_header)
        .header(REFERER, ROBLOX_REFERER)
        .send()
        .map_err(|err| map_network_error(&err, "usermoderation.roblox.com"))?;

    if let AuthResponseAction::Abort(_) =
        inspect_response_headers(response.status(), response.headers(), false)
    {
        return Ok(ModerationStatus::CheckRequired);
    }

    match response.status() {
        StatusCode::NO_CONTENT => Ok(ModerationStatus::AllGood),
        StatusCode::OK => {
            let bytes = response
                .bytes()
                .map_err(|_| "Failed to read moderation response from Roblox.".to_string())?;
            parse_not_approved_response(&bytes)
        }
        StatusCode::TOO_MANY_REQUESTS => {
            Err("Roblox rate-limited moderation check (HTTP 429).".to_string())
        }
        status => Err(format!(
            "Roblox moderation API returned HTTP {}.",
            status.as_u16()
        )),
    }
}

fn sanitize_moderation_reason(raw: &str) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let truncated: String = collapsed.chars().take(160).collect();
    Some(truncated)
}

fn parse_not_approved_response(bytes: &[u8]) -> Result<ModerationStatus, String> {
    let trimmed = std::str::from_utf8(bytes)
        .map_err(|_| "Unexpected moderation response encoding from Roblox.".to_string())?
        .trim();
    if trimmed.is_empty() || trimmed == "{}" || trimmed == "null" {
        return Ok(ModerationStatus::AllGood);
    }

    let parsed: NotApprovedResponse = serde_json::from_str(trimmed)
        .map_err(|_| "Unexpected moderation response format from Roblox.".to_string())?;

    if parsed.is_terms_agreement_required == Some(true) {
        return Ok(ModerationStatus::TermsPending);
    }

    let desc_raw = parsed
        .punishment_type_description
        .as_deref()
        .or(parsed.punishment_type.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"));

    let utterance_reason = parsed
        .bad_utterances
        .as_deref()
        .and_then(|list| {
            list.iter()
                .filter_map(|u| u.abuse_type.as_deref())
                .find_map(sanitize_moderation_reason)
        });

    let reason = parsed
        .message_to_user
        .as_deref()
        .and_then(sanitize_moderation_reason)
        .or_else(|| parsed.reason.as_deref().and_then(sanitize_moderation_reason))
        .or(utterance_reason)
        .or_else(|| desc_raw.and_then(sanitize_moderation_reason));

    if let Some(desc) = desc_raw {
        let lower = desc.to_ascii_lowercase();
        if lower.contains("term") || lower.contains("agreement") {
            return Ok(ModerationStatus::TermsPending);
        }
        if lower.contains("warn") || lower.contains("remind") {
            return Ok(ModerationStatus::Warning { reason });
        }
        if lower.contains("ban")
            || lower.contains("suspend")
            || lower.contains("delete")
            || lower.contains("terminat")
            || lower.contains("poison")
        {
            return Ok(ModerationStatus::Banned { reason });
        }
        return Ok(ModerationStatus::Warning { reason });
    }

    if let Some(msg) = &reason {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("terms") && (lower.contains("agree") || lower.contains("accept")) {
            return Ok(ModerationStatus::TermsPending);
        }
    }

    if parsed.punishment_id.unwrap_or(0) > 0 {
        return Ok(ModerationStatus::Warning { reason });
    }

    Ok(ModerationStatus::AllGood)
}

pub fn parse_target(input: &str) -> Result<ParsedTarget, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Enter a PlaceId, Roblox URL, VIP/Share link, or deep link.".to_string());
    }

    // 1. Raw numeric PlaceId
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let place_id = parse_positive_place_id(trimmed)?;
        return Ok(ParsedTarget::Direct(LaunchTarget {
            place_id,
            private_server_link_code: None,
            game_instance_id: None,
        }));
    }

    // 2. Native `roblox-player:` launcher URI
    if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "roblox-player:") {
        return parse_roblox_player_uri(rest).map(ParsedTarget::Direct);
    }

    // 3. `roblox://` deep link
    if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "roblox://") {
        return parse_roblox_deep_link(rest).map(ParsedTarget::Direct);
    }

    // 4. Standard Roblox HTTP/HTTPS URL (`/games/...` or `/share?...`)
    let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
    let (base, query) = match without_fragment.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (without_fragment, None),
    };

    let without_scheme = strip_prefix_ignore_ascii_case(base, "https://")
        .or_else(|| strip_prefix_ignore_ascii_case(base, "http://"))
        .ok_or_else(|| {
            "Enter a PlaceId, roblox.com URL, Share link, or roblox:// deep link.".to_string()
        })?;

    let (host, path) = without_scheme
        .split_once('/')
        .ok_or_else(|| "Roblox URL must include /games/<PlaceId> or /share?code=...".to_string())?;

    let host_lower = host.to_ascii_lowercase();
    if host_lower != "www.roblox.com"
        && host_lower != "roblox.com"
        && host_lower != "web.roblox.com"
        && host_lower != "m.roblox.com"
    {
        return Err("URL must be a roblox.com link.".to_string());
    }

    let mut segments = path.split('/').filter(|s| !s.is_empty());
    let first = segments.next().unwrap_or("");

    if first.eq_ignore_ascii_case("share") || first.eq_ignore_ascii_case("share-links") {
        let q = query.ok_or_else(|| "Share link is missing ?code= parameter.".to_string())?;
        return parse_share_link_query(q);
    }

    if !first.eq_ignore_ascii_case("games") {
        return Err("Roblox URL must be a /games/<PlaceId> or /share link.".to_string());
    }

    let id_segment = segments
        .next()
        .ok_or_else(|| "Missing PlaceId in Roblox game URL.".to_string())?;
    let place_id = parse_positive_place_id(id_segment)?;

    let (private_server_link_code, game_instance_id) = match query {
        Some(q) => extract_optional_target_params(q)?,
        None => (None, None),
    };

    Ok(ParsedTarget::Direct(LaunchTarget {
        place_id,
        private_server_link_code,
        game_instance_id,
    }))
}

fn parse_positive_place_id(raw: &str) -> Result<u64, String> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Invalid PlaceId.".to_string());
    }
    let place_id = raw
        .parse::<u64>()
        .map_err(|_| "Invalid PlaceId.".to_string())?;
    if place_id == 0 {
        return Err("PlaceId must be greater than 0.".to_string());
    }
    Ok(place_id)
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        s.get(prefix.len()..)
    } else {
        None
    }
}

fn is_safe_param_value(val: &str) -> bool {
    !val.is_empty()
        && !val
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
}

fn parse_share_link_query(query: &str) -> Result<ParsedTarget, String> {
    let mut code: Option<String> = None;
    let mut link_type: Option<String> = None;

    for (key, value) in parse_query_pairs(query) {
        if (key.eq_ignore_ascii_case("code") || key.eq_ignore_ascii_case("linkId"))
            && !value.is_empty()
        {
            if !is_safe_param_value(&value)
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Err("Share link code contains invalid characters.".to_string());
            }
            code = Some(value);
        } else if (key.eq_ignore_ascii_case("type") || key.eq_ignore_ascii_case("linkType"))
            && !value.is_empty()
        {
            if !value.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err("Share link type contains invalid characters.".to_string());
            }
            link_type = Some(value);
        }
    }

    let code = code.ok_or_else(|| "Share link is missing a valid code parameter.".to_string())?;
    let link_type = link_type.unwrap_or_else(|| "Server".to_string());
    Ok(ParsedTarget::ShareLink { code, link_type })
}

fn parse_roblox_deep_link(rest: &str) -> Result<LaunchTarget, String> {
    let without_fragment = rest.split('#').next().unwrap_or(rest);
    let query = match without_fragment.split_once('?') {
        Some((_, q)) => q,
        None => without_fragment,
    };
    extract_launch_target_from_query(query)
}

fn parse_roblox_player_uri(rest: &str) -> Result<LaunchTarget, String> {
    for part in rest.split('+') {
        if let Some(encoded_url) = strip_prefix_ignore_ascii_case(part, "placelauncherurl:") {
            let decoded_once = percent_decode(encoded_url);
            let decoded = if decoded_once.contains("%3F") || decoded_once.contains("%3f") {
                percent_decode(&decoded_once)
            } else {
                decoded_once
            };
            let (_, query) = decoded.split_once('?').ok_or_else(|| {
                "roblox-player: URI is missing PlaceLauncher query parameters.".to_string()
            })?;
            return extract_launch_target_from_query(query);
        }
    }
    Err("roblox-player: URI is missing placelauncherurl.".to_string())
}

fn extract_launch_target_from_query(query: &str) -> Result<LaunchTarget, String> {
    let mut place_id: Option<u64> = None;
    for (key, value) in parse_query_pairs(query) {
        if key.eq_ignore_ascii_case("placeId") {
            place_id = Some(parse_positive_place_id(&value)?);
            break;
        }
    }
    let place_id = place_id.ok_or_else(|| "Link is missing a valid placeId.".to_string())?;
    let (private_server_link_code, game_instance_id) = extract_optional_target_params(query)?;
    Ok(LaunchTarget {
        place_id,
        private_server_link_code,
        game_instance_id,
    })
}

fn extract_optional_target_params(
    query: &str,
) -> Result<(Option<String>, Option<String>), String> {
    let mut private_server_link_code = None;
    let mut game_instance_id = None;

    for (key, value) in parse_query_pairs(query) {
        if value.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case("privateServerLinkCode")
            || key.eq_ignore_ascii_case("linkCode")
        {
            if !is_safe_param_value(&value) {
                return Err("Private server link code contains invalid characters.".to_string());
            }
            private_server_link_code = Some(value);
        } else if key.eq_ignore_ascii_case("gameInstanceId")
            || key.eq_ignore_ascii_case("jobId")
            || key.eq_ignore_ascii_case("gameId")
        {
            if !is_safe_param_value(&value) {
                return Err("Server JobId contains invalid characters.".to_string());
            }
            game_instance_id = Some(value);
        }
    }

    Ok((private_server_link_code, game_instance_id))
}

fn parse_query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_string(), percent_decode(v)))
        .collect()
}

pub fn resolve_share_link(
    cookie: &str,
    code: &str,
    link_type: &str,
) -> Result<LaunchTarget, String> {
    let cookie_header = build_cookie_header(cookie)?;
    let client = build_http_client()?;
    let payload = ResolveShareLinkRequest {
        link_id: code,
        link_type,
    };

    let mut response = client
        .post(RESOLVE_SHARE_LINK_URL)
        .timeout(SHARE_LINK_HTTP_TIMEOUT)
        .header(COOKIE, cookie_header.clone())
        .header(ORIGIN, ROBLOX_ORIGIN)
        .header(REFERER, ROBLOX_REFERER)
        .json(&payload)
        .send()
        .map_err(|err| map_network_error(&err, "apis.roblox.com"))?;

    match inspect_response_headers(response.status(), response.headers(), true) {
        AuthResponseAction::Abort(msg) => return Err(msg),
        AuthResponseAction::RetryWithCsrf(csrf_token) => {
            response = client
                .post(RESOLVE_SHARE_LINK_URL)
                .timeout(SHARE_LINK_HTTP_TIMEOUT)
                .header(COOKIE, cookie_header)
                .header(ORIGIN, ROBLOX_ORIGIN)
                .header(REFERER, ROBLOX_REFERER)
                .header("x-csrf-token", csrf_token)
                .json(&payload)
                .send()
                .map_err(|err| map_network_error(&err, "apis.roblox.com"))?;

            if let AuthResponseAction::Abort(msg) =
                inspect_response_headers(response.status(), response.headers(), false)
            {
                return Err(msg);
            }
        }
        AuthResponseAction::Proceed => {}
    }

    match response.status() {
        StatusCode::OK => {
            let bytes = response
                .bytes()
                .map_err(|_| "Failed to read share link response from Roblox.".to_string())?;
            parse_resolve_link_response(&bytes)
        }
        StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST => {
            Err("Share link is invalid or expired.".to_string())
        }
        StatusCode::TOO_MANY_REQUESTS => {
            Err("Roblox rate-limited share link resolution. Try again shortly.".to_string())
        }
        status => Err(format!(
            "Roblox share link API returned HTTP {}.",
            status.as_u16()
        )),
    }
}

fn parse_resolve_link_response(bytes: &[u8]) -> Result<LaunchTarget, String> {
    let parsed: ResolveShareLinkResponse = serde_json::from_slice(bytes)
        .map_err(|_| "Unexpected share link response format from Roblox.".to_string())?;

    if let Some(ps) = parsed.private_server_invite_data {
        if let Some(status) = ps.status.as_deref()
            && !status.eq_ignore_ascii_case("Valid")
        {
            return Err(format!("Private server invite link is {status}."));
        }
        let place_id = ps
            .place_id
            .filter(|&id| id > 0)
            .ok_or_else(|| "Share link did not include a valid PlaceId.".to_string())?;
        let link_code = ps
            .link_code
            .or(ps.private_server_link_code)
            .filter(|c| is_safe_param_value(c));
        return Ok(LaunchTarget {
            place_id,
            private_server_link_code: link_code,
            game_instance_id: None,
        });
    }

    if let Some(exp) = parsed.experience_invite_data {
        if let Some(status) = exp.status.as_deref()
            && !status.eq_ignore_ascii_case("Valid")
        {
            return Err(format!("Experience invite link is {status}."));
        }
        let place_id = exp
            .place_id
            .filter(|&id| id > 0)
            .ok_or_else(|| "Share link did not include a valid PlaceId.".to_string())?;
        let instance_id = exp
            .instance_id
            .or(exp.game_instance_id)
            .filter(|id| is_safe_param_value(id));
        return Ok(LaunchTarget {
            place_id,
            private_server_link_code: None,
            game_instance_id: instance_id,
        });
    }

    Err("Share link did not resolve to a valid Roblox game or server.".to_string())
}

pub fn generate_auth_ticket(cookie: &str) -> Result<String, String> {
    let cookie_header = build_cookie_header(cookie)?;
    let client = build_http_client()?;

    let first_response = client
        .post(AUTH_TICKET_URL)
        .header(COOKIE, cookie_header.clone())
        .header(ORIGIN, ROBLOX_ORIGIN)
        .header(REFERER, ROBLOX_REFERER)
        .header(CONTENT_TYPE, "application/json")
        .body("")
        .send()
        .map_err(|err| map_network_error(&err, "auth.roblox.com"))?;

    let csrf_token = match inspect_response_headers(
        first_response.status(),
        first_response.headers(),
        true,
    ) {
        AuthResponseAction::Abort(msg) => return Err(msg),
        AuthResponseAction::RetryWithCsrf(token) => token,
        AuthResponseAction::Proceed => match first_response.status() {
            StatusCode::FORBIDDEN => {
                return Err("Roblox did not return an x-csrf-token.".to_string());
            }
            StatusCode::TOO_MANY_REQUESTS => {
                return Err(
                    "Roblox rate-limited this request. Wait a moment and try again.".to_string(),
                );
            }
            status => {
                return Err(format!(
                    "Roblox auth ticket handshake returned HTTP {}.",
                    status.as_u16()
                ));
            }
        },
    };

    let second_response = client
        .post(AUTH_TICKET_URL)
        .header(COOKIE, cookie_header)
        .header(ORIGIN, ROBLOX_ORIGIN)
        .header(REFERER, ROBLOX_REFERER)
        .header(CONTENT_TYPE, "application/json")
        .header("x-csrf-token", csrf_token)
        .body("")
        .send()
        .map_err(|err| map_network_error(&err, "auth.roblox.com"))?;

    if let AuthResponseAction::Abort(msg) =
        inspect_response_headers(second_response.status(), second_response.headers(), false)
    {
        return Err(msg);
    }

    match second_response.status() {
        StatusCode::OK => {
            let ticket = second_response
                .headers()
                .get("rbx-authentication-ticket")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "Roblox did not return an authentication ticket.".to_string())?;
            Ok(ticket.to_string())
        }
        StatusCode::TOO_MANY_REQUESTS => {
            Err("Roblox rate-limited this request. Wait a moment and try again.".to_string())
        }
        status => Err(format!(
            "Roblox auth ticket request returned HTTP {}.",
            status.as_u16()
        )),
    }
}

pub fn resolve_roblox_client(
    selection: &ClientSelection,
    custom_path: Option<&str>,
) -> Result<ResolvedClient, String> {
    match selection {
        ClientSelection::Custom => {
            if let Some(raw) = custom_path {
                let trimmed = raw.trim().trim_matches('"').trim();
                if !trimmed.is_empty() {
                    let path = PathBuf::from(trimmed);
                    if path.is_file() {
                        return Ok(ResolvedClient::Custom(path));
                    }
                }
            }
            Err("Custom Roblox client path is not set or does not exist.".to_string())
        }
        ClientSelection::Portable(version) => {
            if !downloader::is_valid_version_name(version) {
                return Err("Selected portable version name is invalid.".to_string());
            }
            let exe_path = downloader::versions_root_dir()?
                .join(version)
                .join("RobloxPlayerBeta.exe");
            if exe_path.is_file() {
                Ok(ResolvedClient::Portable {
                    version: version.clone(),
                    path: exe_path,
                })
            } else {
                Err(format!("Portable build {version} is missing."))
            }
        }
        ClientSelection::Auto => {
            let roaming = std::env::var_os("APPDATA").map(PathBuf::from);
            let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
            let prog_files_x86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
            Ok(resolve_auto_in_roots(
                roaming.as_deref(),
                local.as_deref(),
                prog_files_x86.as_deref(),
            ))
        }
    }
}

fn resolve_auto_in_roots(
    roaming_appdata: Option<&Path>,
    local_appdata: Option<&Path>,
    program_files_x86: Option<&Path>,
) -> ResolvedClient {
    let groups: &[(&str, &[Option<PathBuf>])] = &[
        (
            "Auto: Froststrap",
            &[
                roaming_appdata.map(|p| p.join(r"Froststrap\Versions")),
                local_appdata.map(|p| p.join(r"Froststrap\Versions")),
            ],
        ),
        (
            "Auto: Voidstrap",
            &[
                local_appdata.map(|p| p.join(r"Voidstrap\Versions")),
                roaming_appdata.map(|p| p.join(r"Voidstrap\Versions")),
            ],
        ),
        (
            "Auto: Bloxstrap",
            &[
                local_appdata.map(|p| p.join(r"Bloxstrap\Versions")),
                roaming_appdata.map(|p| p.join(r"Bloxstrap\Versions")),
            ],
        ),
        (
            "Auto: Fishstrap",
            &[
                local_appdata.map(|p| p.join(r"Fishstrap\Versions")),
                roaming_appdata.map(|p| p.join(r"Fishstrap\Versions")),
            ],
        ),
        (
            "Auto: Roblox",
            &[
                local_appdata.map(|p| p.join(r"Roblox\Versions")),
                program_files_x86.map(|p| p.join(r"Roblox\Versions")),
            ],
        ),
    ];

    for (label, candidate_dirs) in groups {
        let mut best: Option<(SystemTime, PathBuf)> = None;
        for dir in candidate_dirs.iter().flatten() {
            if let Some((modified, path)) = find_newest_version_exe(dir)
                && best.as_ref().is_none_or(|(best_time, _)| modified > *best_time)
            {
                best = Some((modified, path));
            }
        }
        if let Some((_, path)) = best {
            return ResolvedClient::Auto { label, path };
        }
    }

    ResolvedClient::UriFallback
}

fn find_newest_version_exe(versions_dir: &Path) -> Option<(SystemTime, PathBuf)> {
    let mut best: Option<(SystemTime, PathBuf)> = None;

    // Support flat layout (`Versions\RobloxPlayerBeta.exe`).
    let direct_exe = versions_dir.join("RobloxPlayerBeta.exe");
    if direct_exe.is_file() {
        let modified = fs::metadata(&direct_exe)
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        best = Some((modified, direct_exe));
    }

    // Support standard `Versions\version-*\RobloxPlayerBeta.exe` layout.
    if let Ok(entries) = fs::read_dir(versions_dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if !name.to_ascii_lowercase().starts_with("version-") {
                continue;
            }
            let exe_path = entry.path().join("RobloxPlayerBeta.exe");
            if !exe_path.is_file() {
                continue;
            }
            let modified = fs::metadata(&exe_path)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);

            if best.as_ref().is_none_or(|(best_time, _)| modified > *best_time) {
                best = Some((modified, exe_path));
            }
        }
    }

    best
}

pub fn new_join_attempt_id() -> String {
    let mut bytes = [0u8; 16];
    storage::fill_random_bytes(&mut bytes);
    // RFC 4122 version 4 and variant 10xx.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

pub fn verify_build_integrity(exe_path: &Path, is_portable: bool) -> Result<(), String> {
    if !exe_path.is_file() {
        return Err("RobloxPlayerBeta.exe was not found at the configured path.".to_string());
    }
    let Some(build_dir) = exe_path.parent() else {
        return Err("Roblox client path is missing its parent build directory.".to_string());
    };

    let app_settings = build_dir.join("AppSettings.xml");
    if !app_settings.is_file() {
        if is_portable {
            return Err(
                "Portable Roblox build is incomplete (missing AppSettings.xml). Delete and reinstall this portable version in Client settings."
                    .to_string(),
            );
        }
        return Err(
            "Roblox build folder is incomplete (missing AppSettings.xml). Repair or reinstall your Roblox client."
                .to_string(),
        );
    }

    let player_dll = build_dir.join("RobloxPlayerBeta.dll");
    if is_portable && !player_dll.is_file() {
        return Err(
            "Portable Roblox build is incomplete (missing RobloxPlayerBeta.dll). Delete and reinstall this portable version in Client settings."
                .to_string(),
        );
    }
    if player_dll.is_file()
        && fs::metadata(&player_dll)
            .map(|m| m.len() == 0)
            .unwrap_or(true)
    {
        if is_portable {
            return Err(
                "Portable Roblox build is corrupted (empty RobloxPlayerBeta.dll). Delete and reinstall this portable version in Client settings."
                    .to_string(),
            );
        }
        return Err(
            "Roblox build folder is corrupted (empty RobloxPlayerBeta.dll). Repair or reinstall your Roblox client."
                .to_string(),
        );
    }

    Ok(())
}

pub fn launch_account(
    cookie: &str,
    browser_tracker_id: &str,
    target: &LaunchTarget,
    selection: &ClientSelection,
    custom_exe: Option<&str>,
    limits: &ResourceLimits,
) -> Result<LaunchOutcome, String> {
    let resolved = resolve_roblox_client(selection, custom_exe)?;

    match &resolved {
        ResolvedClient::Portable { path, .. } => verify_build_integrity(path, true)?,
        ResolvedClient::Custom(path) | ResolvedClient::Auto { path, .. } => {
            verify_build_integrity(path, false)?;
        }
        ResolvedClient::UriFallback => {}
    }

    let ticket = generate_auth_ticket(cookie)?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "System clock error while preparing launch.".to_string())?;
    let launch_time_ms = now.as_millis();

    let trimmed_tracker = browser_tracker_id.trim();
    let tracker_id = if trimmed_tracker.len() == 12
        && trimmed_tracker.bytes().all(|b| b.is_ascii_digit())
    {
        trimmed_tracker.to_string()
    } else {
        storage::generate_browser_tracker_id()
    };

    let join_attempt_id = new_join_attempt_id();
    let place_launcher_url = build_place_launcher_url(target, &tracker_id, &join_attempt_id);
    let protocol_uri = build_protocol_uri(&ticket, launch_time_ms, &place_launcher_url, &tracker_id);

    match resolved {
        ResolvedClient::Custom(exe_path)
        | ResolvedClient::Portable { path: exe_path, .. }
        | ResolvedClient::Auto { path: exe_path, .. } => {
            spawn_roblox_direct(&exe_path, &protocol_uri, limits)
        }
        ResolvedClient::UriFallback => {
            open_uri(&protocol_uri)?;
            Ok(LaunchOutcome {
                child: None,
                limit_warning: None,
            })
        }
    }
}

fn spawn_roblox_direct(
    exe_path: &Path,
    protocol_uri: &str,
    limits: &ResourceLimits,
) -> Result<LaunchOutcome, String> {
    let mut cmd = Command::new(exe_path);
    if let Some(dir) = exe_path.parent() {
        cmd.current_dir(dir);
    }
    cmd.arg(protocol_uri);

    let child = cmd
        .spawn()
        .map_err(|err| format!("Failed to start RobloxPlayerBeta.exe ({}).", err.kind()))?;

    let limit_warning = if limits.is_any_active() {
        limits::apply_limits_to_child(&child, limits).err()
    } else {
        None
    };

    Ok(LaunchOutcome {
        child: Some(child),
        limit_warning,
    })
}

pub fn fetch_presence(
    cookie: &str,
    user_ids: &[u64],
) -> Result<HashMap<u64, PresenceStatus>, String> {
    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let cookie_header = build_cookie_header(cookie)?;
    let client = build_http_client()?;
    let payload = PresenceRequest { user_ids };

    let mut response = client
        .post(PRESENCE_USERS_URL)
        .header(COOKIE, cookie_header.clone())
        .header(ORIGIN, ROBLOX_ORIGIN)
        .header(REFERER, ROBLOX_REFERER)
        .json(&payload)
        .send()
        .map_err(|err| map_network_error(&err, "presence.roblox.com"))?;

    match inspect_response_headers(response.status(), response.headers(), true) {
        AuthResponseAction::Abort(msg) => return Err(msg),
        AuthResponseAction::RetryWithCsrf(csrf_token) => {
            response = client
                .post(PRESENCE_USERS_URL)
                .header(COOKIE, cookie_header)
                .header(ORIGIN, ROBLOX_ORIGIN)
                .header(REFERER, ROBLOX_REFERER)
                .header("x-csrf-token", csrf_token)
                .json(&payload)
                .send()
                .map_err(|err| map_network_error(&err, "presence.roblox.com"))?;

            if let AuthResponseAction::Abort(msg) =
                inspect_response_headers(response.status(), response.headers(), false)
            {
                return Err(msg);
            }
        }
        AuthResponseAction::Proceed => {}
    }

    match response.status() {
        StatusCode::OK => {
            let parsed: PresenceResponse = response
                .json()
                .map_err(|_| "Unexpected presence response from Roblox.".to_string())?;
            let mut map = HashMap::with_capacity(parsed.user_presences.len());
            for entry in parsed.user_presences {
                let status = match entry.user_presence_type {
                    0 => PresenceStatus::Offline,
                    1 => PresenceStatus::Online,
                    2 => PresenceStatus::InGame,
                    3 => PresenceStatus::Studio,
                    _ => PresenceStatus::Unknown,
                };
                map.insert(entry.user_id, status);
            }
            Ok(map)
        }
        StatusCode::TOO_MANY_REQUESTS => {
            Err("Roblox rate-limited presence lookup. Try again shortly.".to_string())
        }
        status => Err(format!(
            "Roblox presence API returned HTTP {}.",
            status.as_u16()
        )),
    }
}

pub fn fetch_avatar_pngs(user_ids: &[u64]) -> Result<HashMap<u64, Vec<u8>>, String> {
    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let ids_param = user_ids
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let url = format!(
        "{AVATAR_HEADSHOT_URL}?userIds={ids_param}&size=150x150&format=Png&isCircular=true"
    );

    let client = build_http_client()?;
    let response = client
        .get(&url)
        .send()
        .map_err(|err| map_network_error(&err, "thumbnails.roblox.com"))?;

    let entries = match response.status() {
        StatusCode::OK => {
            let parsed: ThumbnailResponse = response
                .json()
                .map_err(|_| "Unexpected thumbnail response from Roblox.".to_string())?;
            parsed.data
        }
        StatusCode::TOO_MANY_REQUESTS => {
            return Err("Roblox rate-limited avatar lookup. Try again shortly.".to_string());
        }
        status => {
            return Err(format!(
                "Roblox thumbnails API returned HTTP {}.",
                status.as_u16()
            ));
        }
    };

    let mut pngs = HashMap::new();
    for entry in entries {
        if entry.state != "Completed" {
            continue;
        }
        let Some(image_url) = entry.image_url else {
            continue;
        };
        if !is_allowed_cdn_url(&image_url) {
            continue;
        }

        if let Ok(img_resp) = client.get(&image_url).send()
            && img_resp.status() == StatusCode::OK
            && let Ok(bytes) = img_resp.bytes()
            && !bytes.is_empty()
            && bytes.len() <= MAX_AVATAR_PNG_BYTES
        {
            pngs.insert(entry.target_id, bytes.to_vec());
        }
    }

    Ok(pngs)
}

fn is_allowed_cdn_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty()
        || authority.contains('@')
        || authority
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return false;
    }
    let host = authority
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    host == "tr.rbxcdn.com" || (host.ends_with(".rbxcdn.com") && host.len() > ".rbxcdn.com".len())
}

fn build_protocol_uri(
    ticket: &str,
    launch_time_ms: u128,
    place_launcher_url: &str,
    browser_tracker_id: &str,
) -> String {
    let encoded_url = percent_encode(place_launcher_url);
    format!(
        "roblox-player:1+launchmode:play+gameinfo:{ticket}+launchtime:{launch_time_ms}+placelauncherurl:{encoded_url}+browsertrackerid:{browser_tracker_id}+robloxLocale:en_us+gameLocale:en_us+channel:+LaunchExp:InApp"
    )
}

fn build_place_launcher_url(
    target: &LaunchTarget,
    browser_tracker_id: &str,
    join_attempt_id: &str,
) -> String {
    let base_query = if let Some(code) = &target.private_server_link_code {
        format!(
            "request=RequestPrivateGame&browserTrackerId={browser_tracker_id}&placeId={}&linkCode={}",
            target.place_id,
            percent_encode(code)
        )
    } else if let Some(job_id) = &target.game_instance_id {
        format!(
            "request=RequestGameJob&browserTrackerId={browser_tracker_id}&placeId={}&gameId={}&isPlayTogetherGame=false",
            target.place_id,
            percent_encode(job_id)
        )
    } else {
        format!(
            "request=RequestGame&browserTrackerId={browser_tracker_id}&placeId={}&isPlayTogetherGame=false",
            target.place_id
        )
    };

    format!(
        "{PLACE_LAUNCHER_BASE}{base_query}&joinAttemptId={join_attempt_id}&joinAttemptOrigin=PlayButton"
    )
}

fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() * 3);
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn open_uri(uri: &str) -> Result<(), String> {
    if uri.contains('\0') {
        return Err("Launch URI contains an invalid null character.".to_string());
    }
    let wide_uri = HSTRING::from(uri);

    // SAFETY: `w!("open")` and `wide_uri` are valid null-terminated UTF-16 strings kept alive
    // for the duration of `ShellExecuteW`, which delegates `roblox-player:` directly to Windows.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &wide_uri,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };

    let code = result.0 as isize;
    if code <= 32 {
        return Err(format!(
            "Failed to open roblox-player: URI (code {code}). Ensure Froststrap or Roblox is installed."
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::thread;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use reqwest::StatusCode;
    use reqwest::header::{HeaderMap, HeaderValue};

    use super::{
        AuthResponseAction, CHALLENGE_ERROR_MSG, ClientSelection, LaunchTarget, ModerationStatus,
        ParsedTarget, ResolvedClient, SESSION_EXPIRED_ERROR_MSG, build_place_launcher_url,
        build_protocol_uri, inspect_response_headers, is_allowed_cdn_url,
        is_session_or_challenge_error, new_join_attempt_id, parse_not_approved_response,
        parse_resolve_link_response, parse_target, resolve_auto_in_roots, resolve_roblox_client,
        verify_build_integrity,
    };

    fn unique_temp_dir(tag: &str) -> Result<std::path::PathBuf, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multiacc_test_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    #[test]
    fn auto_detect_picks_newest_version_and_respects_priority() -> Result<(), String> {
        let root = unique_temp_dir("auto_client")?;
        let roaming = root.join("Roaming");
        let local = root.join("Local");

        let roblox_ver = local.join("Roblox").join("Versions").join("version-roblox");
        let frost_old = roaming
            .join("Froststrap")
            .join("Versions")
            .join("version-old");
        let frost_new = roaming
            .join("Froststrap")
            .join("Versions")
            .join("version-new");
        fs::create_dir_all(&roblox_ver).map_err(|e| e.to_string())?;
        fs::create_dir_all(&frost_old).map_err(|e| e.to_string())?;
        fs::create_dir_all(&frost_new).map_err(|e| e.to_string())?;

        let roblox_exe = roblox_ver.join("RobloxPlayerBeta.exe");
        let frost_old_exe = frost_old.join("RobloxPlayerBeta.exe");
        let frost_new_exe = frost_new.join("RobloxPlayerBeta.exe");

        fs::write(&roblox_exe, b"old-roblox").map_err(|e| e.to_string())?;
        fs::write(&frost_old_exe, b"old-frost").map_err(|e| e.to_string())?;
        thread::sleep(Duration::from_millis(30));
        fs::write(&frost_new_exe, b"new-frost").map_err(|e| e.to_string())?;

        let resolved = resolve_auto_in_roots(Some(&roaming), Some(&local), None);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(
            resolved,
            ResolvedClient::Auto {
                label: "Auto: Froststrap",
                path: frost_new_exe,
            }
        );
        Ok(())
    }

    #[test]
    fn auto_detect_supports_voidstrap_and_flat_versions_layout() -> Result<(), String> {
        let root = unique_temp_dir("voidstrap_flat")?;
        let local = root.join("Local");
        let prog_x86 = root.join("ProgramFilesX86");

        let void_versions = local.join("Voidstrap").join("Versions");
        let roblox_x86 = prog_x86.join("Roblox").join("Versions").join("version-x86");
        fs::create_dir_all(&void_versions).map_err(|e| e.to_string())?;
        fs::create_dir_all(&roblox_x86).map_err(|e| e.to_string())?;

        let void_exe = void_versions.join("RobloxPlayerBeta.exe");
        fs::write(&void_exe, b"void").map_err(|e| e.to_string())?;
        fs::write(roblox_x86.join("RobloxPlayerBeta.exe"), b"x86").map_err(|e| e.to_string())?;

        let resolved = resolve_auto_in_roots(None, Some(&local), Some(&prog_x86));
        let _ = fs::remove_dir_all(&root);

        assert_eq!(
            resolved,
            ResolvedClient::Auto {
                label: "Auto: Voidstrap",
                path: void_exe,
            }
        );
        Ok(())
    }

    #[test]
    fn custom_path_resolution_validates_existence() -> Result<(), String> {
        let root = unique_temp_dir("custom_client")?;
        let exe = root.join("RobloxPlayerBeta.exe");
        fs::write(&exe, b"stub").map_err(|e| e.to_string())?;

        let quoted = format!("\"{}\"", exe.display());
        let ok = resolve_roblox_client(&ClientSelection::Custom, Some(&quoted))?;
        assert_eq!(ok, ResolvedClient::Custom(exe.clone()));

        let missing = root.join("missing_RobloxPlayerBeta.exe");
        let err = resolve_roblox_client(&ClientSelection::Custom, Some(&missing.to_string_lossy()));
        let _ = fs::remove_dir_all(&root);

        assert!(err.is_err());
        Ok(())
    }

    #[test]
    fn cdn_host_validation() {
        assert!(is_allowed_cdn_url(
            "https://tr.rbxcdn.com/30DAY-AvatarHeadshot-abc/150/150/AvatarHeadshot/Png/isCircular"
        ));
        assert!(is_allowed_cdn_url("https://t0.rbxcdn.com/sample.png"));
        assert!(!is_allowed_cdn_url("http://tr.rbxcdn.com/sample.png"));
        assert!(!is_allowed_cdn_url("https://evil.com/tr.rbxcdn.com"));
        assert!(!is_allowed_cdn_url("https://notrbxcdn.com/sample.png"));
        assert!(!is_allowed_cdn_url("https://tr.rbxcdn.com@evil.com/sample.png"));
        assert!(!is_allowed_cdn_url("https://.rbxcdn.com/sample.png"));
    }

    #[test]
    fn parse_raw_place_id() -> Result<(), String> {
        let target = parse_target("  4483381587  ")?;
        assert_eq!(
            target,
            ParsedTarget::Direct(LaunchTarget {
                place_id: 4483381587,
                private_server_link_code: None,
                game_instance_id: None,
            })
        );
        Ok(())
    }

    #[test]
    fn parse_standard_game_url() -> Result<(), String> {
        let target = parse_target("https://www.roblox.com/games/4483381587/a-literal-baseplate")?;
        assert_eq!(
            target,
            ParsedTarget::Direct(LaunchTarget {
                place_id: 4483381587,
                private_server_link_code: None,
                game_instance_id: None,
            })
        );
        Ok(())
    }

    #[test]
    fn parse_private_server_url() -> Result<(), String> {
        let target = parse_target(
            "https://www.roblox.com/games/4483381587/a-literal-baseplate?privateServerLinkCode=98765432109876543210",
        )?;
        assert_eq!(
            target,
            ParsedTarget::Direct(LaunchTarget {
                place_id: 4483381587,
                private_server_link_code: Some("98765432109876543210".to_string()),
                game_instance_id: None,
            })
        );
        Ok(())
    }

    #[test]
    fn parse_share_link_variants() -> Result<(), String> {
        let typed = parse_target("https://www.roblox.com/share?code=ab12cd34&type=Server")?;
        assert_eq!(
            typed,
            ParsedTarget::ShareLink {
                code: "ab12cd34".to_string(),
                link_type: "Server".to_string(),
            }
        );

        let default_type = parse_target("https://roblox.com/share-links?code=xyz_99")?;
        assert_eq!(
            default_type,
            ParsedTarget::ShareLink {
                code: "xyz_99".to_string(),
                link_type: "Server".to_string(),
            }
        );
        Ok(())
    }

    #[test]
    fn parse_roblox_deep_links() -> Result<(), String> {
        let job_link = parse_target(
            "roblox://experiences/start?placeId=123456&gameInstanceId=550e8400-e29b-41d4-a716-446655440000",
        )?;
        assert_eq!(
            job_link,
            ParsedTarget::Direct(LaunchTarget {
                place_id: 123456,
                private_server_link_code: None,
                game_instance_id: Some("550e8400-e29b-41d4-a716-446655440000".to_string()),
            })
        );

        let vip_deep = parse_target(
            "roblox://experiences/start?placeId=123456&linkCode=9988776655",
        )?;
        assert_eq!(
            vip_deep,
            ParsedTarget::Direct(LaunchTarget {
                place_id: 123456,
                private_server_link_code: Some("9988776655".to_string()),
                game_instance_id: None,
            })
        );
        Ok(())
    }

    #[test]
    fn parse_roblox_player_uri_decodes_placelauncher() -> Result<(), String> {
        let uri = "roblox-player:1+launchmode:play+gameinfo:TICKET+launchtime:12345+placelauncherurl:https%3A%2F%2Fwww.roblox.com%2FGame%2FPlaceLauncher.ashx%3Frequest%3DRequestGameJob%26browserTrackerId%3D100000000001%26placeId%3D777888%26gameId%3Djob-uuid-42%26isPlayTogetherGame%3Dfalse+browsertrackerid:100000000001+channel:+LaunchExp:InApp";
        let target = parse_target(uri)?;
        assert_eq!(
            target,
            ParsedTarget::Direct(LaunchTarget {
                place_id: 777888,
                private_server_link_code: None,
                game_instance_id: Some("job-uuid-42".to_string()),
            })
        );
        Ok(())
    }

    #[test]
    fn join_attempt_id_is_valid_unique_uuid_v4() {
        let id1 = new_join_attempt_id();
        let id2 = new_join_attempt_id();
        assert_ne!(id1, id2);
        for id in [&id1, &id2] {
            let parts: Vec<&str> = id.split('-').collect();
            assert_eq!(parts.len(), 5);
            assert_eq!(parts[0].len(), 8);
            assert_eq!(parts[1].len(), 4);
            assert_eq!(parts[2].len(), 4);
            assert_eq!(parts[3].len(), 4);
            assert_eq!(parts[4].len(), 12);
            assert!(parts[2].starts_with('4'), "UUID must be version 4: {id}");
            assert!(
                matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'),
                "UUID must have RFC 4122 variant: {id}"
            );
            assert!(parts
                .iter()
                .all(|p| p.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))));
        }
    }

    #[test]
    fn place_launcher_url_and_protocol_uri_match_modern_format() {
        let tracker = "123456789012";
        let join_id = "11111111-2222-4333-8444-555555555555";

        let std_target = LaunchTarget {
            place_id: 111,
            private_server_link_code: None,
            game_instance_id: None,
        };
        let pub_url = build_place_launcher_url(&std_target, tracker, join_id);
        assert_eq!(
            pub_url,
            "https://www.roblox.com/Game/PlaceLauncher.ashx?request=RequestGame&browserTrackerId=123456789012&placeId=111&isPlayTogetherGame=false&joinAttemptId=11111111-2222-4333-8444-555555555555&joinAttemptOrigin=PlayButton"
        );

        let job_target = LaunchTarget {
            place_id: 111,
            private_server_link_code: None,
            game_instance_id: Some("abc-123".to_string()),
        };
        assert_eq!(
            build_place_launcher_url(&job_target, tracker, join_id),
            "https://www.roblox.com/Game/PlaceLauncher.ashx?request=RequestGameJob&browserTrackerId=123456789012&placeId=111&gameId=abc-123&isPlayTogetherGame=false&joinAttemptId=11111111-2222-4333-8444-555555555555&joinAttemptOrigin=PlayButton"
        );

        let vip_target = LaunchTarget {
            place_id: 111,
            private_server_link_code: Some("vip999".to_string()),
            game_instance_id: None,
        };
        assert_eq!(
            build_place_launcher_url(&vip_target, tracker, join_id),
            "https://www.roblox.com/Game/PlaceLauncher.ashx?request=RequestPrivateGame&browserTrackerId=123456789012&placeId=111&linkCode=vip999&joinAttemptId=11111111-2222-4333-8444-555555555555&joinAttemptOrigin=PlayButton"
        );

        let uri = build_protocol_uri("TICKET_ABC", 1_700_000_000_000, &pub_url, tracker);
        assert!(uri.starts_with(
            "roblox-player:1+launchmode:play+gameinfo:TICKET_ABC+launchtime:1700000000000+placelauncherurl:"
        ));
        assert!(uri.ends_with(
            "+browsertrackerid:123456789012+robloxLocale:en_us+gameLocale:en_us+channel:+LaunchExp:InApp"
        ));
    }

    #[test]
    fn build_integrity_check_validates_portable_and_standard_dirs() -> Result<(), String> {
        let dir = unique_temp_dir("build_integrity")?;
        let exe = dir.join("RobloxPlayerBeta.exe");
        let app_settings = dir.join("AppSettings.xml");
        let dll = dir.join("RobloxPlayerBeta.dll");

        // Missing exe fails.
        assert!(verify_build_integrity(&exe, true).is_err());

        // Missing AppSettings.xml fails for both portable and standard.
        fs::write(&exe, b"exe").map_err(|e| e.to_string())?;
        assert!(verify_build_integrity(&exe, true).is_err());
        assert!(verify_build_integrity(&exe, false).is_err());

        // With AppSettings.xml but missing DLL: portable fails, non-portable succeeds.
        fs::write(&app_settings, b"<Settings/>").map_err(|e| e.to_string())?;
        assert!(verify_build_integrity(&exe, true).is_err());
        assert!(verify_build_integrity(&exe, false).is_ok());

        // Empty DLL fails.
        fs::write(&dll, b"").map_err(|e| e.to_string())?;
        assert!(verify_build_integrity(&exe, true).is_err());
        assert!(verify_build_integrity(&exe, false).is_err());

        // Non-empty DLL succeeds for both.
        fs::write(&dll, b"dll").map_err(|e| e.to_string())?;
        assert!(verify_build_integrity(&exe, true).is_ok());
        assert!(verify_build_integrity(&exe, false).is_ok());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn resolve_share_link_json_parsing() -> Result<(), String> {
        let ps_json = br#"{"privateServerInviteData":{"status":"Valid","placeId":4483381587,"linkCode":"123456"}}"#;
        assert_eq!(
            parse_resolve_link_response(ps_json)?,
            LaunchTarget {
                place_id: 4483381587,
                private_server_link_code: Some("123456".to_string()),
                game_instance_id: None,
            }
        );

        let exp_json = br#"{"experienceInviteData":{"status":"Valid","placeId":999,"instanceId":"job-xyz"}}"#;
        assert_eq!(
            parse_resolve_link_response(exp_json)?,
            LaunchTarget {
                place_id: 999,
                private_server_link_code: None,
                game_instance_id: Some("job-xyz".to_string()),
            }
        );

        let expired = br#"{"privateServerInviteData":{"status":"Expired","placeId":999}}"#;
        assert!(parse_resolve_link_response(expired).is_err());
        Ok(())
    }

    #[test]
    fn reject_invalid_targets() {
        assert!(parse_target("").is_err());
        assert!(parse_target("0").is_err());
        assert!(parse_target("not-a-place").is_err());
        assert!(parse_target("https://example.com/games/4483381587").is_err());
        assert!(parse_target("https://www.roblox.com/users/12345/profile").is_err());
        assert!(parse_target("https://www.roblox.com/share?type=Server").is_err());
    }

    #[test]
    fn challenge_header_aborts_without_csrf_retry() {
        let mut headers = HeaderMap::new();
        headers.insert("rblx-challenge-id", HeaderValue::from_static("chal-123"));
        headers.insert("x-csrf-token", HeaderValue::from_static("csrf-abc"));

        let action = inspect_response_headers(StatusCode::FORBIDDEN, &headers, true);
        assert_eq!(
            action,
            AuthResponseAction::Abort(CHALLENGE_ERROR_MSG.to_string())
        );
        assert!(is_session_or_challenge_error(CHALLENGE_ERROR_MSG));

        let mut type_only = HeaderMap::new();
        type_only.insert("rblx-challenge-type", HeaderValue::from_static("captcha"));
        assert_eq!(
            inspect_response_headers(StatusCode::FORBIDDEN, &type_only, true),
            AuthResponseAction::Abort(CHALLENGE_ERROR_MSG.to_string())
        );

        let empty = HeaderMap::new();
        assert_eq!(
            inspect_response_headers(StatusCode::UNAUTHORIZED, &empty, true),
            AuthResponseAction::Abort(SESSION_EXPIRED_ERROR_MSG.to_string())
        );
        assert!(is_session_or_challenge_error(SESSION_EXPIRED_ERROR_MSG));

        let mut csrf_only = HeaderMap::new();
        csrf_only.insert("x-csrf-token", HeaderValue::from_static("csrf-abc"));
        assert_eq!(
            inspect_response_headers(StatusCode::FORBIDDEN, &csrf_only, true),
            AuthResponseAction::RetryWithCsrf(HeaderValue::from_static("csrf-abc"))
        );
        assert_eq!(
            inspect_response_headers(StatusCode::FORBIDDEN, &csrf_only, false),
            AuthResponseAction::Proceed
        );
    }

    #[test]
    fn parse_not_approved_moderation_variants() -> Result<(), String> {
        assert_eq!(parse_not_approved_response(b"")?, ModerationStatus::AllGood);
        assert_eq!(
            parse_not_approved_response(b"{}")?,
            ModerationStatus::AllGood
        );
        assert_eq!(
            parse_not_approved_response(
                br#"{"punishmentId":0,"punishmentTypeDescription":null}"#
            )?,
            ModerationStatus::AllGood
        );

        let warn_json = br#"{"punishmentId":12,"punishmentTypeDescription":"Warn","messageToUser":"Spamming in chat"}"#;
        assert_eq!(
            parse_not_approved_response(warn_json)?,
            ModerationStatus::Warning {
                reason: Some("Spamming in chat".to_string()),
            }
        );

        let ban_json = br#"{"punishmentId":99,"punishmentTypeDescription":"Ban 3 Days","messageToUser":"Harassment"}"#;
        assert_eq!(
            parse_not_approved_response(ban_json)?,
            ModerationStatus::Banned {
                reason: Some("Harassment".to_string()),
            }
        );

        let del_json =
            br#"{"type":"Delete","badUtterances":[{"abuseType":"Scamming"}]}"#;
        assert_eq!(
            parse_not_approved_response(del_json)?,
            ModerationStatus::Banned {
                reason: Some("Scamming".to_string()),
            }
        );

        let terms_flag = br#"{"isTermsAgreementRequired":true}"#;
        assert_eq!(
            parse_not_approved_response(terms_flag)?,
            ModerationStatus::TermsPending
        );

        let terms_desc = br#"{"punishmentTypeDescription":"TermsOfUse"}"#;
        assert_eq!(
            parse_not_approved_response(terms_desc)?,
            ModerationStatus::TermsPending
        );

        Ok(())
    }
}
