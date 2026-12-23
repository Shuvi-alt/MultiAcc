use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use reqwest::blocking::Client;
use reqwest::header::{COOKIE, HeaderValue};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};

const PAGE_PAUSE: Duration = Duration::from_millis(250);

static RANDOM_SEED_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ServerFindMode {
    #[default]
    BestFit,
    Fullest,
    Emptiest,
    LowestPing,
    Random,
}

impl ServerFindMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::BestFit => "Best Fit",
            Self::Fullest => "Fullest",
            Self::Emptiest => "Emptiest",
            Self::LowestPing => "Low Ping",
            Self::Random => "Random",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PublicServer {
    pub id: String,
    pub playing: u32,
    pub max_players: u32,
    pub ping: Option<u32>,
    pub fps: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayabilityInfo {
    pub universe_id: u64,
    pub is_playable: bool,
    pub playable_status: String,
}

#[derive(Deserialize)]
struct PublicServersResponse {
    #[serde(rename = "nextPageCursor")]
    next_page_cursor: Option<String>,
    data: Vec<PublicServerDto>,
}

#[derive(Deserialize)]
struct PublicServerDto {
    id: String,
    #[serde(default)]
    playing: u32,
    #[serde(rename = "maxPlayers", default)]
    max_players: u32,
    ping: Option<u32>,
    fps: Option<f32>,
}

#[derive(Deserialize)]
struct UniverseResponse {
    #[serde(rename = "universeId")]
    universe_id: Option<u64>,
}

#[derive(Deserialize)]
struct PlayabilityEntryDto {
    #[serde(rename = "universeId")]
    universe_id: u64,
    #[serde(rename = "isPlayable")]
    is_playable: bool,
    #[serde(rename = "playableStatus")]
    playable_status: Option<String>,
}

fn build_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(Policy::none())
        .build()
        .map_err(|_| "Failed to initialize HTTP client.".to_string())
}

fn percent_encode_query(input: &str) -> String {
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

pub fn fetch_public_servers(place_id: u64, max_pages: usize) -> Result<Vec<PublicServer>, String> {
    let client = build_client()?;
    let pages = max_pages.max(1);
    let mut all_servers = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut cursor: Option<String> = None;

    for page_idx in 0..pages {
        if page_idx > 0 {
            thread::sleep(PAGE_PAUSE);
        }

        let mut url = format!(
            "https://games.roblox.com/v1/games/{place_id}/servers/Public?sortOrder=Desc&limit=100&excludeFullGames=true"
        );
        if let Some(c) = &cursor {
            url.push_str("&cursor=");
            url.push_str(&percent_encode_query(c));
        }

        let response = client.get(&url).send().map_err(|err| {
            if err.is_timeout() {
                "Server list request to Roblox timed out.".to_string()
            } else {
                "Failed to connect to games.roblox.com.".to_string()
            }
        })?;

        match response.status() {
            StatusCode::OK => {
                let bytes = response
                    .bytes()
                    .map_err(|_| "Failed to read server list from Roblox.".to_string())?;
                let (servers, next_cursor) = parse_public_servers_response(&bytes)?;
                for srv in servers {
                    if seen_ids.insert(srv.id.clone()) {
                        all_servers.push(srv);
                    }
                }
                match next_cursor {
                    Some(next) if !next.is_empty() => cursor = Some(next),
                    _ => break,
                }
            }
            StatusCode::TOO_MANY_REQUESTS => {
                if !all_servers.is_empty() {
                    break;
                }
                return Err(
                    "Rate limited by Roblox (HTTP 429). Wait a moment and retry.".to_string(),
                );
            }
            StatusCode::NOT_FOUND => {
                return Err("PlaceId not found or has no public servers.".to_string());
            }
            status => {
                if !all_servers.is_empty() {
                    break;
                }
                return Err(format!(
                    "Roblox server list API returned HTTP {}.",
                    status.as_u16()
                ));
            }
        }
    }

    Ok(all_servers)
}

fn parse_public_servers_response(
    bytes: &[u8],
) -> Result<(Vec<PublicServer>, Option<String>), String> {
    let parsed: PublicServersResponse = serde_json::from_slice(bytes)
        .map_err(|_| "Unexpected server list response format from Roblox.".to_string())?;

    let servers = parsed
        .data
        .into_iter()
        .filter(|s| !s.id.trim().is_empty() && s.max_players > 0)
        .map(|s| PublicServer {
            id: s.id,
            playing: s.playing,
            max_players: s.max_players,
            ping: s.ping,
            fps: s.fps,
        })
        .collect();

    Ok((servers, parsed.next_page_cursor))
}

pub fn select_server(
    servers: &[PublicServer],
    group_size: usize,
    mode: ServerFindMode,
) -> Option<PublicServer> {
    filter_matching_servers(servers, group_size, mode, 1)
        .into_iter()
        .next()
}

pub fn filter_matching_servers(
    servers: &[PublicServer],
    group_size: usize,
    mode: ServerFindMode,
    limit: usize,
) -> Vec<PublicServer> {
    if limit == 0 {
        return Vec::new();
    }
    let needed = group_size.max(1).min(u32::MAX as usize) as u32;
    let mut eligible: Vec<PublicServer> = servers
        .iter()
        .filter(|s| s.max_players.saturating_sub(s.playing) >= needed)
        .cloned()
        .collect();

    let ping_rank = |s: &PublicServer| s.ping.unwrap_or(u32::MAX);
    let open_slots = |s: &PublicServer| s.max_players.saturating_sub(s.playing);

    match mode {
        ServerFindMode::BestFit => {
            eligible.sort_by(|a, b| {
                open_slots(a)
                    .cmp(&open_slots(b))
                    .then_with(|| ping_rank(a).cmp(&ping_rank(b)))
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
        ServerFindMode::Fullest => {
            eligible.sort_by(|a, b| {
                b.playing
                    .cmp(&a.playing)
                    .then_with(|| ping_rank(a).cmp(&ping_rank(b)))
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
        ServerFindMode::Emptiest => {
            eligible.sort_by(|a, b| {
                a.playing
                    .cmp(&b.playing)
                    .then_with(|| ping_rank(a).cmp(&ping_rank(b)))
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
        ServerFindMode::LowestPing => {
            eligible.sort_by(|a, b| {
                a.ping
                    .is_none()
                    .cmp(&b.ping.is_none())
                    .then_with(|| ping_rank(a).cmp(&ping_rank(b)))
                    .then_with(|| open_slots(a).cmp(&open_slots(b)))
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
        ServerFindMode::Random => {
            let now_nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            let seq = RANDOM_SEED_COUNTER.fetch_add(1, Ordering::Relaxed);
            let seed = now_nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            eligible.sort_by_key(|s| {
                let mut hasher = DefaultHasher::new();
                seed.hash(&mut hasher);
                s.id.hash(&mut hasher);
                hasher.finish()
            });
        }
    }

    eligible.truncate(limit);
    eligible
}

pub fn resolve_universe_id(place_id: u64) -> Result<u64, String> {
    let client = build_client()?;
    let url = format!("https://apis.roblox.com/universes/v1/places/{place_id}/universe");
    let response = client
        .get(&url)
        .send()
        .map_err(|_| "Failed to reach apis.roblox.com for UniverseId.".to_string())?;

    match response.status() {
        StatusCode::OK => {
            let parsed: UniverseResponse = response
                .json()
                .map_err(|_| "Unexpected UniverseId response from Roblox.".to_string())?;
            parsed
                .universe_id
                .filter(|&id| id > 0)
                .ok_or_else(|| "Could not resolve UniverseId for this PlaceId.".to_string())
        }
        StatusCode::TOO_MANY_REQUESTS => Err("HTTP 429 rate limited".to_string()),
        status => Err(format!("UniverseId API returned HTTP {}", status.as_u16())),
    }
}

pub fn check_playability(cookie: &str, universe_id: u64) -> Result<PlayabilityInfo, String> {
    let trimmed = cookie.trim();
    if trimmed.is_empty() {
        return Err("Invalid or expired .ROBLOSECURITY cookie.".to_string());
    }
    let header_value = HeaderValue::from_str(&format!(".ROBLOSECURITY={trimmed}"))
        .map_err(|_| "Cookie contains invalid characters.".to_string())?;

    let client = build_client()?;
    let url = format!(
        "https://games.roblox.com/v1/games/multiget-playability-status?universeIds={universe_id}"
    );
    let response = client
        .get(&url)
        .header(COOKIE, header_value)
        .send()
        .map_err(|_| "Failed to connect to games.roblox.com.".to_string())?;

    match response.status() {
        StatusCode::OK => {
            let bytes = response
                .bytes()
                .map_err(|_| "Failed to read playability response.".to_string())?;
            parse_playability_response(&bytes, universe_id)
        }
        StatusCode::UNAUTHORIZED => Err("Invalid or expired .ROBLOSECURITY cookie.".to_string()),
        StatusCode::TOO_MANY_REQUESTS => Err("HTTP 429 rate limited".to_string()),
        status => Err(format!(
            "Playability API returned HTTP {}",
            status.as_u16()
        )),
    }
}

fn parse_playability_response(bytes: &[u8], universe_id: u64) -> Result<PlayabilityInfo, String> {
    let entries: Vec<PlayabilityEntryDto> = serde_json::from_slice(bytes)
        .map_err(|_| "Unexpected playability response format from Roblox.".to_string())?;

    let entry = entries
        .into_iter()
        .find(|e| e.universe_id == universe_id)
        .ok_or_else(|| "No playability status returned for this experience.".to_string())?;

    Ok(PlayabilityInfo {
        universe_id: entry.universe_id,
        is_playable: entry.is_playable,
        playable_status: entry
            .playable_status
            .unwrap_or_else(|| "Unknown".to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        PlayabilityInfo, PublicServer, ServerFindMode, filter_matching_servers,
        parse_playability_response, parse_public_servers_response, select_server,
    };

    fn sample_servers() -> Vec<PublicServer> {
        vec![
            PublicServer {
                id: "srv-almost-full".to_string(),
                playing: 18,
                max_players: 20, // 2 open
                ping: Some(85),
                fps: Some(59.5),
            },
            PublicServer {
                id: "srv-tight-fit".to_string(),
                playing: 17,
                max_players: 20, // 3 open
                ping: Some(70),
                fps: Some(60.0),
            },
            PublicServer {
                id: "srv-low-ping".to_string(),
                playing: 10,
                max_players: 20, // 10 open
                ping: Some(32),
                fps: Some(60.0),
            },
            PublicServer {
                id: "srv-empty".to_string(),
                playing: 2,
                max_players: 20, // 18 open
                ping: None,
                fps: None,
            },
        ]
    }

    #[test]
    fn selection_modes_pick_expected_servers() {
        let servers = sample_servers();

        // Group of 3 excludes srv-almost-full (only 2 open).
        assert_eq!(
            select_server(&servers, 3, ServerFindMode::BestFit).map(|s| s.id),
            Some("srv-tight-fit".to_string())
        );
        assert_eq!(
            select_server(&servers, 3, ServerFindMode::Fullest).map(|s| s.id),
            Some("srv-tight-fit".to_string())
        );
        assert_eq!(
            select_server(&servers, 1, ServerFindMode::Fullest).map(|s| s.id),
            Some("srv-almost-full".to_string())
        );
        assert_eq!(
            select_server(&servers, 3, ServerFindMode::Emptiest).map(|s| s.id),
            Some("srv-empty".to_string())
        );
        assert_eq!(
            select_server(&servers, 3, ServerFindMode::LowestPing).map(|s| s.id),
            Some("srv-low-ping".to_string())
        );

        let random_pick = select_server(&servers, 3, ServerFindMode::Random);
        assert!(random_pick.is_some());
        if let Some(s) = random_pick {
            assert!(s.max_players - s.playing >= 3);
        }
    }

    #[test]
    fn group_size_filtering_and_empty_fit() {
        let servers = sample_servers();
        let top2 = filter_matching_servers(&servers, 3, ServerFindMode::BestFit, 2);
        assert_eq!(top2.len(), 2);
        assert_eq!(top2[0].id, "srv-tight-fit");
        assert_eq!(top2[1].id, "srv-low-ping");

        // No server has 19+ open slots.
        assert_eq!(select_server(&servers, 19, ServerFindMode::BestFit), None);
    }

    #[test]
    fn parse_public_servers_and_playability_json() -> Result<(), String> {
        let servers_json = br#"{
            "nextPageCursor": "cursor_abc",
            "data": [
                {"id": "job-1", "playing": 12, "maxPlayers": 20, "ping": 48, "fps": 59.8},
                {"id": "job-2", "playing": 5, "maxPlayers": 10}
            ]
        }"#;
        let (servers, cursor) = parse_public_servers_response(servers_json)?;
        assert_eq!(cursor.as_deref(), Some("cursor_abc"));
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].id, "job-1");
        assert_eq!(servers[0].ping, Some(48));
        assert_eq!(servers[1].ping, None);

        let playable_json = br#"[
            {"universeId": 12345, "isPlayable": false, "playableStatus": "PurchaseRequired"}
        ]"#;
        let info = parse_playability_response(playable_json, 12345)?;
        assert_eq!(
            info,
            PlayabilityInfo {
                universe_id: 12345,
                is_playable: false,
                playable_status: "PurchaseRequired".to_string(),
            }
        );
        Ok(())
    }
}
