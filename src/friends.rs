use std::collections::{HashMap, HashSet};
use std::thread;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{CONTENT_TYPE, COOKIE, ORIGIN, REFERER};
use serde::{Deserialize, Serialize};

use crate::roblox::{
    self, AuthResponseAction, CHALLENGE_ERROR_MSG, PresenceStatus, ROBLOX_ORIGIN, ROBLOX_REFERER,
};

const PRESENCE_USERS_URL: &str = "https://presence.roblox.com/v1/presence/users";
const USERNAMES_TO_USERS_URL: &str = "https://users.roblox.com/v1/usernames/users";
const MAX_FRIEND_PRESENCE_BATCH: usize = 50;

pub const MAKE_FRIENDS_ACTION_PAUSE: Duration = Duration::from_secs(1);

pub type UserPresence = PresenceStatus;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FriendGraphMode {
    #[default]
    Mesh,
    Star,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FriendPair {
    pub from_user_id: u64,
    pub to_user_id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FriendActionOutcome {
    Sent,
    Accepted,
    AlreadyFriendsOrPending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FriendPairOutcome {
    Connected,
    AlreadyFriends,
    RequestSentPendingAccept,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FriendInfo {
    pub user_id: u64,
    pub username: String,
    pub display_name: String,
    pub presence: UserPresence,
    pub place_id: Option<u64>,
    pub game_id: Option<String>,
    pub last_location: Option<String>,
}

impl FriendInfo {
    pub fn is_joinable(&self) -> bool {
        self.presence == UserPresence::InGame
            && self.place_id.is_some_and(|id| id > 0)
            && self
                .game_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerLookupResult {
    Joinable {
        user_id: u64,
        username: String,
        place_id: u64,
        job_id: String,
        game_name: Option<String>,
    },
    JoinsDisabledOrHidden {
        username: String,
        status_text: String,
    },
    Offline {
        username: String,
    },
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FriendsListResponse {
    data: Vec<FriendEntry>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FriendEntry {
    id: u64,
    name: String,
    #[serde(rename = "displayName")]
    display_name: String,
    #[serde(rename = "isOnline")]
    is_online: Option<bool>,
    #[serde(rename = "isDeleted")]
    is_deleted: Option<bool>,
}

#[derive(Serialize)]
struct PresenceBatchRequest<'a> {
    #[serde(rename = "userIds")]
    user_ids: &'a [u64],
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DetailedPresenceResponse {
    #[serde(rename = "userPresences")]
    user_presences: Vec<DetailedPresenceEntry>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct DetailedPresenceEntry {
    #[serde(rename = "userId")]
    user_id: u64,
    #[serde(rename = "userPresenceType")]
    user_presence_type: u8,
    #[serde(rename = "placeId")]
    place_id: Option<u64>,
    #[serde(rename = "gameId")]
    game_id: Option<String>,
    #[serde(rename = "lastLocation")]
    last_location: Option<String>,
}

#[derive(Serialize)]
struct UsernamesLookupRequest<'a> {
    usernames: &'a [&'a str],
    #[serde(rename = "excludeBannedUsers")]
    exclude_banned_users: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UsernamesLookupResponse {
    data: Vec<UsernameLookupEntry>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UsernameLookupEntry {
    id: u64,
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RequestFriendshipResponse {
    #[serde(rename = "isCaptchaRequired")]
    is_captcha_required: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RobloxErrorsEnvelope {
    errors: Vec<RobloxErrorItem>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RobloxErrorItem {
    code: Option<i64>,
    message: Option<String>,
}

pub fn validate_username(input: &str) -> Result<String, String> {
    let trimmed = input.trim().trim_start_matches('@').trim();
    if trimmed.is_empty() {
        return Err("Enter a Roblox username.".to_string());
    }
    if trimmed.len() > 50 {
        return Err("Username is too long.".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err("Username may only contain letters, numbers, and underscores.".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn resolve_username_to_id(username: &str) -> Result<(u64, String), String> {
    let clean = validate_username(username)?;
    let client = roblox::build_http_client()?;
    let names = [clean.as_str()];
    let payload = UsernamesLookupRequest {
        usernames: &names,
        exclude_banned_users: true,
    };

    let response = client
        .post(USERNAMES_TO_USERS_URL)
        .header(ORIGIN, ROBLOX_ORIGIN)
        .header(REFERER, ROBLOX_REFERER)
        .json(&payload)
        .send()
        .map_err(|err| roblox::map_network_error(&err, "users.roblox.com"))?;

    match response.status() {
        StatusCode::OK => {
            let bytes = response
                .bytes()
                .map_err(|_| "Failed to read username lookup response.".to_string())?;
            parse_username_resolution(&bytes, &clean)
        }
        StatusCode::TOO_MANY_REQUESTS => {
            Err("Roblox rate-limited username lookup (HTTP 429). Wait a moment and retry.".to_string())
        }
        status => Err(format!(
            "Roblox users API returned HTTP {}.",
            status.as_u16()
        )),
    }
}

pub fn fetch_friends_in_game(cookie: &str, user_id: u64) -> Result<Vec<FriendInfo>, String> {
    let cookie_header = roblox::build_cookie_header(cookie)?;
    let client = roblox::build_http_client()?;
    let url = format!("https://friends.roblox.com/v1/users/{user_id}/friends");

    let response = client
        .get(&url)
        .header(COOKIE, cookie_header)
        .header(REFERER, ROBLOX_REFERER)
        .send()
        .map_err(|err| roblox::map_network_error(&err, "friends.roblox.com"))?;

    if let AuthResponseAction::Abort(msg) =
        roblox::inspect_response_headers(response.status(), response.headers(), false)
    {
        return Err(msg);
    }

    let friends_bytes = match response.status() {
        StatusCode::OK => response
            .bytes()
            .map_err(|_| "Failed to read friends list from Roblox.".to_string())?,
        StatusCode::TOO_MANY_REQUESTS => {
            return Err(
                "Roblox rate-limited friends lookup (HTTP 429). Wait a moment and retry."
                    .to_string(),
            );
        }
        status => {
            return Err(format!(
                "Roblox friends API returned HTTP {}.",
                status.as_u16()
            ));
        }
    };

    let mut entries = parse_friends_list(&friends_bytes)?;
    entries.retain(|f| f.id > 0 && f.is_deleted != Some(true));
    if entries.is_empty() {
        return Ok(Vec::new());
    }

    // Prioritize friends marked online so a single 50-ID presence batch covers active friends first.
    entries.sort_by_key(|f| !f.is_online.unwrap_or(false));
    let batch_ids: Vec<u64> = entries
        .iter()
        .take(MAX_FRIEND_PRESENCE_BATCH)
        .map(|f| f.id)
        .collect();

    let presence_map = fetch_detailed_presence(cookie, &batch_ids)?;
    Ok(merge_and_sort_friends(&entries, &presence_map))
}

pub fn lookup_player_join_target(
    cookie: &str,
    username: &str,
) -> Result<PlayerLookupResult, String> {
    let (user_id, canonical_name) = resolve_username_to_id(username)?;
    let presence_map = fetch_detailed_presence(cookie, &[user_id])?;
    let entry = presence_map.get(&user_id);
    Ok(classify_player_presence(user_id, &canonical_name, entry))
}

pub fn build_friend_pairs(
    selected_ids: &[u64],
    mode: FriendGraphMode,
    center_id: Option<u64>,
) -> Vec<FriendPair> {
    let mut seen = HashSet::new();
    let unique: Vec<u64> = selected_ids
        .iter()
        .copied()
        .filter(|&id| id > 0 && seen.insert(id))
        .collect();

    if unique.len() < 2 {
        return Vec::new();
    }

    match mode {
        FriendGraphMode::Mesh => {
            let mut pairs = Vec::with_capacity(unique.len() * (unique.len() - 1) / 2);
            for i in 0..unique.len() {
                for j in (i + 1)..unique.len() {
                    pairs.push(FriendPair {
                        from_user_id: unique[i],
                        to_user_id: unique[j],
                    });
                }
            }
            pairs
        }
        FriendGraphMode::Star => {
            let center = center_id
                .filter(|id| unique.contains(id))
                .unwrap_or(unique[0]);
            unique
                .into_iter()
                .filter(|&id| id != center)
                .map(|other| FriendPair {
                    from_user_id: center,
                    to_user_id: other,
                })
                .collect()
        }
    }
}

pub fn send_friend_request(
    cookie: &str,
    target_user_id: u64,
) -> Result<FriendActionOutcome, String> {
    let url = format!("https://friends.roblox.com/v1/users/{target_user_id}/request-friendship");
    let (status, bytes) = post_friends_action(cookie, &url)?;
    classify_send_response(status, &bytes)
}

pub fn accept_friend_request(
    cookie: &str,
    requester_user_id: u64,
) -> Result<FriendActionOutcome, String> {
    let url =
        format!("https://friends.roblox.com/v1/users/{requester_user_id}/accept-friend-request");
    let (status, bytes) = post_friends_action(cookie, &url)?;
    classify_accept_response(status, &bytes)
}

pub fn connect_pair(
    from_cookie: &str,
    from_id: u64,
    to_cookie: &str,
    to_id: u64,
) -> Result<FriendPairOutcome, String> {
    let send_outcome = send_friend_request(from_cookie, to_id)?;
    thread::sleep(MAKE_FRIENDS_ACTION_PAUSE);
    let accept_outcome = accept_friend_request(to_cookie, from_id)?;
    Ok(combine_pair_outcomes(send_outcome, accept_outcome))
}

fn post_friends_action(cookie: &str, url: &str) -> Result<(StatusCode, Vec<u8>), String> {
    let cookie_header = roblox::build_cookie_header(cookie)?;
    let client = roblox::build_http_client()?;

    let mut response = client
        .post(url)
        .header(COOKIE, cookie_header.clone())
        .header(ORIGIN, ROBLOX_ORIGIN)
        .header(REFERER, ROBLOX_REFERER)
        .header(CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .map_err(|err| roblox::map_network_error(&err, "friends.roblox.com"))?;

    match roblox::inspect_response_headers(response.status(), response.headers(), true) {
        AuthResponseAction::Abort(msg) => return Err(msg),
        AuthResponseAction::RetryWithCsrf(csrf_token) => {
            response = client
                .post(url)
                .header(COOKIE, cookie_header)
                .header(ORIGIN, ROBLOX_ORIGIN)
                .header(REFERER, ROBLOX_REFERER)
                .header(CONTENT_TYPE, "application/json")
                .header("x-csrf-token", csrf_token)
                .body("{}")
                .send()
                .map_err(|err| roblox::map_network_error(&err, "friends.roblox.com"))?;

            if let AuthResponseAction::Abort(msg) =
                roblox::inspect_response_headers(response.status(), response.headers(), false)
            {
                return Err(msg);
            }
        }
        AuthResponseAction::Proceed => {}
    }

    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err("Rate limited by Roblox (HTTP 429).".to_string());
    }

    let bytes = response
        .bytes()
        .map_err(|_| "Failed to read friends action response from Roblox.".to_string())?;
    Ok((status, bytes.to_vec()))
}

fn extract_roblox_error_info(bytes: &[u8]) -> (Option<i64>, String) {
    let parsed: RobloxErrorsEnvelope = serde_json::from_slice(bytes).unwrap_or_default();
    if let Some(first) = parsed.errors.first() {
        let msg = first
            .message
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        (first.code, msg)
    } else {
        (None, String::new())
    }
}

fn classify_send_response(
    status: StatusCode,
    bytes: &[u8],
) -> Result<FriendActionOutcome, String> {
    match status {
        StatusCode::OK => {
            if let Ok(parsed) = serde_json::from_slice::<RequestFriendshipResponse>(bytes)
                && parsed.is_captcha_required == Some(true)
            {
                return Err(CHALLENGE_ERROR_MSG.to_string());
            }
            Ok(FriendActionOutcome::Sent)
        }
        StatusCode::BAD_REQUEST | StatusCode::CONFLICT => {
            let (code, msg) = extract_roblox_error_info(bytes);
            if msg.contains("captcha") || msg.contains("challenge") {
                return Err(CHALLENGE_ERROR_MSG.to_string());
            }
            if msg.contains("already")
                || msg.contains("pending")
                || msg.contains("exists")
                || matches!(code, Some(10 | 11 | 14))
            {
                return Ok(FriendActionOutcome::AlreadyFriendsOrPending);
            }
            Err(format!(
                "Friend request rejected (HTTP {}).",
                status.as_u16()
            ))
        }
        StatusCode::TOO_MANY_REQUESTS => Err("Rate limited by Roblox (HTTP 429).".to_string()),
        other => Err(format!("Friend request failed (HTTP {}).", other.as_u16())),
    }
}

fn classify_accept_response(
    status: StatusCode,
    bytes: &[u8],
) -> Result<FriendActionOutcome, String> {
    match status {
        StatusCode::OK => Ok(FriendActionOutcome::Accepted),
        StatusCode::BAD_REQUEST | StatusCode::CONFLICT => {
            let (code, msg) = extract_roblox_error_info(bytes);
            if msg.contains("captcha") || msg.contains("challenge") {
                return Err(CHALLENGE_ERROR_MSG.to_string());
            }
            if msg.contains("already")
                || msg.contains("does not exist")
                || msg.contains("not found")
                || matches!(code, Some(10 | 11))
            {
                return Ok(FriendActionOutcome::AlreadyFriendsOrPending);
            }
            Err(format!(
                "Accept friend request rejected (HTTP {}).",
                status.as_u16()
            ))
        }
        StatusCode::TOO_MANY_REQUESTS => Err("Rate limited by Roblox (HTTP 429).".to_string()),
        other => Err(format!(
            "Accept friend request failed (HTTP {}).",
            other.as_u16()
        )),
    }
}

fn combine_pair_outcomes(
    send: FriendActionOutcome,
    accept: FriendActionOutcome,
) -> FriendPairOutcome {
    match (send, accept) {
        (_, FriendActionOutcome::Accepted) => FriendPairOutcome::Connected,
        (
            FriendActionOutcome::AlreadyFriendsOrPending,
            FriendActionOutcome::AlreadyFriendsOrPending,
        ) => FriendPairOutcome::AlreadyFriends,
        (FriendActionOutcome::Sent, FriendActionOutcome::AlreadyFriendsOrPending) => {
            FriendPairOutcome::RequestSentPendingAccept
        }
        (FriendActionOutcome::Accepted, FriendActionOutcome::AlreadyFriendsOrPending)
        | (_, FriendActionOutcome::Sent) => FriendPairOutcome::Connected,
    }
}

fn fetch_detailed_presence(
    cookie: &str,
    user_ids: &[u64],
) -> Result<HashMap<u64, DetailedPresenceEntry>, String> {
    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let cookie_header = roblox::build_cookie_header(cookie)?;
    let client = roblox::build_http_client()?;
    let payload = PresenceBatchRequest { user_ids };

    let mut response = client
        .post(PRESENCE_USERS_URL)
        .header(COOKIE, cookie_header.clone())
        .header(ORIGIN, ROBLOX_ORIGIN)
        .header(REFERER, ROBLOX_REFERER)
        .json(&payload)
        .send()
        .map_err(|err| roblox::map_network_error(&err, "presence.roblox.com"))?;

    match roblox::inspect_response_headers(response.status(), response.headers(), true) {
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
                .map_err(|err| roblox::map_network_error(&err, "presence.roblox.com"))?;

            if let AuthResponseAction::Abort(msg) =
                roblox::inspect_response_headers(response.status(), response.headers(), false)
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
                .map_err(|_| "Failed to read presence response from Roblox.".to_string())?;
            parse_detailed_presence(&bytes)
        }
        StatusCode::TOO_MANY_REQUESTS => {
            Err("Roblox rate-limited presence lookup (HTTP 429). Wait a moment and retry.".to_string())
        }
        status => Err(format!(
            "Roblox presence API returned HTTP {}.",
            status.as_u16()
        )),
    }
}

fn map_presence_type(raw: u8) -> UserPresence {
    match raw {
        0 => UserPresence::Offline,
        1 => UserPresence::Online,
        2 => UserPresence::InGame,
        3 => UserPresence::Studio,
        _ => UserPresence::Unknown,
    }
}

fn clean_opt_string(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_friends_list(bytes: &[u8]) -> Result<Vec<FriendEntry>, String> {
    let parsed: FriendsListResponse = serde_json::from_slice(bytes)
        .map_err(|_| "Unexpected friends list format from Roblox.".to_string())?;
    Ok(parsed.data)
}

fn parse_detailed_presence(bytes: &[u8]) -> Result<HashMap<u64, DetailedPresenceEntry>, String> {
    let parsed: DetailedPresenceResponse = serde_json::from_slice(bytes)
        .map_err(|_| "Unexpected presence response format from Roblox.".to_string())?;
    let mut map = HashMap::with_capacity(parsed.user_presences.len());
    for entry in parsed.user_presences {
        map.insert(entry.user_id, entry);
    }
    Ok(map)
}

fn parse_username_resolution(bytes: &[u8], requested: &str) -> Result<(u64, String), String> {
    let parsed: UsernamesLookupResponse = serde_json::from_slice(bytes)
        .map_err(|_| "Unexpected username lookup response from Roblox.".to_string())?;
    let entry = parsed
        .data
        .into_iter()
        .find(|e| e.id > 0 && !e.name.trim().is_empty())
        .ok_or_else(|| format!("Player '{requested}' was not found on Roblox."))?;
    Ok((entry.id, entry.name))
}

fn merge_and_sort_friends(
    entries: &[FriendEntry],
    presence_map: &HashMap<u64, DetailedPresenceEntry>,
) -> Vec<FriendInfo> {
    let mut result = Vec::new();
    for friend in entries {
        let Some(p) = presence_map.get(&friend.id) else {
            continue;
        };
        let presence = map_presence_type(p.user_presence_type);
        if matches!(presence, UserPresence::Offline | UserPresence::Unknown) {
            continue;
        }
        let place_id = p.place_id.filter(|&id| id > 0);
        let game_id = clean_opt_string(p.game_id.as_deref());
        let last_location = clean_opt_string(p.last_location.as_deref());
        let display_name = if friend.display_name.trim().is_empty() {
            friend.name.clone()
        } else {
            friend.display_name.clone()
        };

        result.push(FriendInfo {
            user_id: friend.id,
            username: friend.name.clone(),
            display_name,
            presence,
            place_id,
            game_id,
            last_location,
        });
    }

    result.sort_by(|a, b| {
        let rank = |f: &FriendInfo| -> u8 {
            if f.is_joinable() {
                0
            } else {
                match f.presence {
                    UserPresence::InGame => 1,
                    UserPresence::Studio => 2,
                    UserPresence::Online => 3,
                    UserPresence::Offline | UserPresence::Unknown => 4,
                }
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| {
                a.display_name
                    .to_ascii_lowercase()
                    .cmp(&b.display_name.to_ascii_lowercase())
            })
            .then_with(|| {
                a.username
                    .to_ascii_lowercase()
                    .cmp(&b.username.to_ascii_lowercase())
            })
    });

    result
}

fn classify_player_presence(
    user_id: u64,
    username: &str,
    entry: Option<&DetailedPresenceEntry>,
) -> PlayerLookupResult {
    let Some(p) = entry else {
        return PlayerLookupResult::Offline {
            username: username.to_string(),
        };
    };

    match map_presence_type(p.user_presence_type) {
        UserPresence::InGame => {
            let place_id = p.place_id.filter(|&id| id > 0);
            let job_id = clean_opt_string(p.game_id.as_deref());
            if let (Some(place_id), Some(job_id)) = (place_id, job_id) {
                let game_name = clean_opt_string(p.last_location.as_deref())
                    .filter(|loc| !loc.eq_ignore_ascii_case("Website"));
                PlayerLookupResult::Joinable {
                    user_id,
                    username: username.to_string(),
                    place_id,
                    job_id,
                    game_name,
                }
            } else {
                PlayerLookupResult::JoinsDisabledOrHidden {
                    username: username.to_string(),
                    status_text: "In game (joins disabled or hidden)".to_string(),
                }
            }
        }
        UserPresence::Studio => PlayerLookupResult::JoinsDisabledOrHidden {
            username: username.to_string(),
            status_text: "In Studio".to_string(),
        },
        UserPresence::Online => PlayerLookupResult::JoinsDisabledOrHidden {
            username: username.to_string(),
            status_text: "Online on website (not in a game)".to_string(),
        },
        UserPresence::Offline | UserPresence::Unknown => PlayerLookupResult::Offline {
            username: username.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use reqwest::StatusCode;

    use super::{
        DetailedPresenceEntry, FriendActionOutcome, FriendGraphMode, FriendPair,
        FriendPairOutcome, PlayerLookupResult, UserPresence, build_friend_pairs,
        classify_accept_response, classify_player_presence, classify_send_response,
        combine_pair_outcomes, merge_and_sort_friends, parse_detailed_presence, parse_friends_list,
        parse_username_resolution, validate_username,
    };

    #[test]
    fn merge_and_sort_friends_prioritizes_joinable_in_game() -> Result<(), String> {
        let friends_json = br#"{
            "data": [
                {"id": 1, "name": "offline_pal", "displayName": "Offline Pal", "isOnline": false},
                {"id": 2, "name": "online_pal", "displayName": "Online Pal", "isOnline": true},
                {"id": 3, "name": "hidden_game", "displayName": "Hidden Game", "isOnline": true},
                {"id": 4, "name": "join_pal", "displayName": "Joinable Pal", "isOnline": true}
            ]
        }"#;
        let presence_json = br#"{
            "userPresences": [
                {"userId": 1, "userPresenceType": 0, "lastLocation": "Website"},
                {"userId": 2, "userPresenceType": 1, "lastLocation": "Website"},
                {"userId": 3, "userPresenceType": 2, "placeId": null, "gameId": null, "lastLocation": "Playing"},
                {"userId": 4, "userPresenceType": 2, "placeId": 2753915549, "gameId": "job-uuid-1", "lastLocation": "Blox Fruits"}
            ]
        }"#;

        let entries = parse_friends_list(friends_json)?;
        let presence = parse_detailed_presence(presence_json)?;
        let merged = merge_and_sort_friends(&entries, &presence);

        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].user_id, 4);
        assert!(merged[0].is_joinable());
        assert_eq!(merged[0].place_id, Some(2753915549));
        assert_eq!(merged[0].game_id.as_deref(), Some("job-uuid-1"));

        assert_eq!(merged[1].user_id, 3);
        assert!(!merged[1].is_joinable());
        assert_eq!(merged[1].presence, UserPresence::InGame);

        assert_eq!(merged[2].user_id, 2);
        assert_eq!(merged[2].presence, UserPresence::Online);
        Ok(())
    }

    #[test]
    fn username_validation_and_resolution_parsing() -> Result<(), String> {
        assert_eq!(validate_username("  @Builderman  ")?, "Builderman");
        assert_eq!(validate_username("Player_123")?, "Player_123");
        assert!(validate_username("").is_err());
        assert!(validate_username("bad name!").is_err());

        let found_json = br#"{"data":[{"id":156,"name":"Builderman","displayName":"Builderman"}]}"#;
        assert_eq!(
            parse_username_resolution(found_json, "builderman")?,
            (156, "Builderman".to_string())
        );

        let missing_json = br#"{"data":[]}"#;
        assert!(parse_username_resolution(missing_json, "nobody").is_err());
        Ok(())
    }

    #[test]
    fn player_lookup_classification_handles_joinable_hidden_and_offline() {
        let joinable = DetailedPresenceEntry {
            user_id: 42,
            user_presence_type: 2,
            place_id: Some(4483381587),
            game_id: Some("job-999".to_string()),
            last_location: Some("Baseplate".to_string()),
        };
        assert_eq!(
            classify_player_presence(42, "TargetUser", Some(&joinable)),
            PlayerLookupResult::Joinable {
                user_id: 42,
                username: "TargetUser".to_string(),
                place_id: 4483381587,
                job_id: "job-999".to_string(),
                game_name: Some("Baseplate".to_string()),
            }
        );

        let hidden_in_game = DetailedPresenceEntry {
            user_id: 42,
            user_presence_type: 2,
            place_id: None,
            game_id: None,
            last_location: Some("Playing".to_string()),
        };
        assert!(matches!(
            classify_player_presence(42, "TargetUser", Some(&hidden_in_game)),
            PlayerLookupResult::JoinsDisabledOrHidden { .. }
        ));

        let online_only = DetailedPresenceEntry {
            user_id: 42,
            user_presence_type: 1,
            place_id: None,
            game_id: None,
            last_location: Some("Website".to_string()),
        };
        assert!(matches!(
            classify_player_presence(42, "TargetUser", Some(&online_only)),
            PlayerLookupResult::JoinsDisabledOrHidden { .. }
        ));

        let offline = DetailedPresenceEntry {
            user_id: 42,
            user_presence_type: 0,
            place_id: None,
            game_id: None,
            last_location: None,
        };
        assert_eq!(
            classify_player_presence(42, "TargetUser", Some(&offline)),
            PlayerLookupResult::Offline {
                username: "TargetUser".to_string(),
            }
        );
        assert_eq!(
            classify_player_presence(42, "TargetUser", None),
            PlayerLookupResult::Offline {
                username: "TargetUser".to_string(),
            }
        );
    }

    #[test]
    fn build_friend_pairs_mesh_and_star() {
        assert!(build_friend_pairs(&[], FriendGraphMode::Mesh, None).is_empty());
        assert!(build_friend_pairs(&[10], FriendGraphMode::Mesh, None).is_empty());
        assert!(build_friend_pairs(&[10, 10], FriendGraphMode::Mesh, None).is_empty());
        assert!(build_friend_pairs(&[10], FriendGraphMode::Star, Some(10)).is_empty());

        let mesh = build_friend_pairs(&[1, 2, 3, 4, 2], FriendGraphMode::Mesh, None);
        assert_eq!(mesh.len(), 6);
        assert!(mesh.iter().all(|p| p.from_user_id != p.to_user_id));
        assert_eq!(
            mesh,
            vec![
                FriendPair { from_user_id: 1, to_user_id: 2 },
                FriendPair { from_user_id: 1, to_user_id: 3 },
                FriendPair { from_user_id: 1, to_user_id: 4 },
                FriendPair { from_user_id: 2, to_user_id: 3 },
                FriendPair { from_user_id: 2, to_user_id: 4 },
                FriendPair { from_user_id: 3, to_user_id: 4 },
            ]
        );

        let star = build_friend_pairs(&[1, 2, 3, 4], FriendGraphMode::Star, Some(3));
        assert_eq!(star.len(), 3);
        assert_eq!(
            star,
            vec![
                FriendPair { from_user_id: 3, to_user_id: 1 },
                FriendPair { from_user_id: 3, to_user_id: 2 },
                FriendPair { from_user_id: 3, to_user_id: 4 },
            ]
        );

        let star_default = build_friend_pairs(&[5, 6, 7], FriendGraphMode::Star, None);
        assert_eq!(
            star_default,
            vec![
                FriendPair { from_user_id: 5, to_user_id: 6 },
                FriendPair { from_user_id: 5, to_user_id: 7 },
            ]
        );
    }

    #[test]
    fn friend_action_and_pair_outcome_classification() -> Result<(), String> {
        assert_eq!(
            classify_send_response(
                StatusCode::OK,
                br#"{"success":true,"isCaptchaRequired":false}"#
            )?,
            FriendActionOutcome::Sent
        );
        assert!(
            classify_send_response(
                StatusCode::OK,
                br#"{"success":false,"isCaptchaRequired":true}"#
            )
            .is_err()
        );
        assert_eq!(
            classify_send_response(
                StatusCode::BAD_REQUEST,
                br#"{"errors":[{"code":10,"message":"The users are already friends."}]}"#
            )?,
            FriendActionOutcome::AlreadyFriendsOrPending
        );
        assert!(classify_send_response(StatusCode::TOO_MANY_REQUESTS, b"").is_err());

        assert_eq!(
            classify_accept_response(StatusCode::OK, br#"{}"#)?,
            FriendActionOutcome::Accepted
        );
        assert_eq!(
            classify_accept_response(
                StatusCode::BAD_REQUEST,
                br#"{"errors":[{"code":10,"message":"The friend request does not exist."}]}"#
            )?,
            FriendActionOutcome::AlreadyFriendsOrPending
        );
        assert!(classify_accept_response(StatusCode::TOO_MANY_REQUESTS, b"").is_err());

        assert_eq!(
            combine_pair_outcomes(FriendActionOutcome::Sent, FriendActionOutcome::Accepted),
            FriendPairOutcome::Connected
        );
        assert_eq!(
            combine_pair_outcomes(
                FriendActionOutcome::AlreadyFriendsOrPending,
                FriendActionOutcome::AlreadyFriendsOrPending
            ),
            FriendPairOutcome::AlreadyFriends
        );
        assert_eq!(
            combine_pair_outcomes(
                FriendActionOutcome::Sent,
                FriendActionOutcome::AlreadyFriendsOrPending
            ),
            FriendPairOutcome::RequestSentPendingAccept
        );
        Ok(())
    }
}
