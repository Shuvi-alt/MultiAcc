use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};

use crate::roblox::{self, ParsedTarget};
use crate::servers;
use crate::storage::GamePreset;

pub const MAX_RECENT_ENTRIES: usize = 12;

const GAME_ICON_URL: &str = "https://thumbnails.roblox.com/v1/places/gameicons";
const MAX_ICON_PNG_BYTES: usize = 5 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VipLink {
    pub label: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FavoriteGame {
    pub place_id: u64,
    pub name: String,
    pub vip_links: Vec<VipLink>,
    pub added_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RecentEntry {
    pub place_id: u64,
    pub name: String,
    pub target: String,
    pub job_id_short: Option<String>,
    pub last_launched_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FavoritesData {
    pub favorites: Vec<FavoriteGame>,
    pub recents: Vec<RecentEntry>,
    pub migrated_from_presets: bool,
}

#[derive(Deserialize)]
struct GamesDetailsResponse {
    data: Vec<GameDetailEntry>,
}

#[derive(Deserialize)]
struct GameDetailEntry {
    name: Option<String>,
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

fn unix_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_generic_place_name(place_id: u64, name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.is_empty() || trimmed == format!("Place {place_id}")
}

fn favorites_file_path() -> Result<PathBuf, String> {
    let appdata = std::env::var_os("APPDATA")
        .ok_or_else(|| "APPDATA environment variable is not set.".to_string())?;
    Ok(PathBuf::from(appdata).join("MultiAcc").join("favorites.json"))
}

pub fn load_favorites() -> Result<FavoritesData, String> {
    let path = favorites_file_path()?;
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(FavoritesData::default()),
        Err(err) => return Err(format!("Failed to read favorites file: {err}")),
    };
    serde_json::from_slice(&bytes).map_err(|_| "Failed to parse favorites file.".to_string())
}

pub fn save_favorites(data: &FavoritesData) -> Result<(), String> {
    let path = favorites_file_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create storage directory: {err}"))?;
    }
    let bytes = serde_json::to_vec_pretty(data)
        .map_err(|_| "Failed to serialize favorites data.".to_string())?;
    fs::write(&path, &bytes).map_err(|err| format!("Failed to write favorites file: {err}"))
}

impl FavoritesData {
    pub fn known_game_name(&self, place_id: u64) -> Option<&str> {
        if let Some(fav) = self.favorites.iter().find(|f| f.place_id == place_id)
            && !is_generic_place_name(place_id, &fav.name)
        {
            return Some(&fav.name);
        }
        if let Some(rec) = self.recents.iter().find(|r| r.place_id == place_id)
            && !is_generic_place_name(place_id, &rec.name)
        {
            return Some(&rec.name);
        }
        None
    }

    pub fn upsert_favorite(
        &mut self,
        place_id: u64,
        name: Option<String>,
        vip_link: Option<VipLink>,
    ) {
        let clean_name = name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty());

        if let Some(existing) = self.favorites.iter_mut().find(|f| f.place_id == place_id) {
            if let Some(new_name) = clean_name
                && is_generic_place_name(place_id, &existing.name)
            {
                existing.name = new_name;
            }
            if let Some(link) = vip_link {
                upsert_vip_link_vec(&mut existing.vip_links, link);
            }
        } else {
            let mut vip_links = Vec::new();
            if let Some(link) = vip_link {
                upsert_vip_link_vec(&mut vip_links, link);
            }
            self.favorites.push(FavoriteGame {
                place_id,
                name: clean_name.unwrap_or_else(|| format!("Place {place_id}")),
                vip_links,
                added_at: unix_secs_now(),
            });
        }
    }

    pub fn remove_favorite(&mut self, place_id: u64) -> bool {
        let before = self.favorites.len();
        self.favorites.retain(|f| f.place_id != place_id);
        self.favorites.len() != before
    }

    pub fn add_vip_link(
        &mut self,
        place_id: u64,
        label: String,
        target: String,
    ) -> Result<(), String> {
        let label = label.trim().to_string();
        let target = target.trim().to_string();
        if label.is_empty() {
            return Err("Enter a label for the VIP link.".to_string());
        }
        if target.is_empty() {
            return Err("Enter a target link.".to_string());
        }
        let Some(fav) = self.favorites.iter_mut().find(|f| f.place_id == place_id) else {
            return Err("Favorite game not found.".to_string());
        };
        upsert_vip_link_vec(&mut fav.vip_links, VipLink { label, target });
        Ok(())
    }

    pub fn remove_vip_link(&mut self, place_id: u64, index: usize) -> bool {
        if let Some(fav) = self.favorites.iter_mut().find(|f| f.place_id == place_id)
            && index < fav.vip_links.len()
        {
            fav.vip_links.remove(index);
            return true;
        }
        false
    }

    pub fn record_recent(
        &mut self,
        place_id: u64,
        name: String,
        target: String,
        job_id_short: Option<String>,
    ) {
        let target_trimmed = target.trim().to_string();
        let resolved_name = if is_generic_place_name(place_id, &name) {
            self.known_game_name(place_id)
                .map(str::to_string)
                .unwrap_or_else(|| format!("Place {place_id}"))
        } else {
            name.trim().to_string()
        };

        self.recents
            .retain(|r| !(r.place_id == place_id && r.target.trim() == target_trimmed));

        self.recents.insert(
            0,
            RecentEntry {
                place_id,
                name: resolved_name,
                target: target_trimmed,
                job_id_short,
                last_launched_at: unix_secs_now(),
            },
        );
        self.recents.truncate(MAX_RECENT_ENTRIES);
    }

    pub fn update_game_name(&mut self, place_id: u64, resolved_name: &str) -> bool {
        let trimmed = resolved_name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let mut changed = false;
        for fav in &mut self.favorites {
            if fav.place_id == place_id && is_generic_place_name(place_id, &fav.name) {
                fav.name = trimmed.to_string();
                changed = true;
            }
        }
        for rec in &mut self.recents {
            if rec.place_id == place_id && is_generic_place_name(place_id, &rec.name) {
                rec.name = trimmed.to_string();
                changed = true;
            }
        }
        changed
    }

    pub fn place_ids_needing_names(&self) -> Vec<u64> {
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        for fav in &self.favorites {
            if is_generic_place_name(fav.place_id, &fav.name) && seen.insert(fav.place_id) {
                ids.push(fav.place_id);
            }
        }
        for rec in &self.recents {
            if is_generic_place_name(rec.place_id, &rec.name) && seen.insert(rec.place_id) {
                ids.push(rec.place_id);
            }
        }
        ids
    }

    pub fn all_place_ids(&self) -> Vec<u64> {
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        for fav in &self.favorites {
            if seen.insert(fav.place_id) {
                ids.push(fav.place_id);
            }
        }
        for rec in &self.recents {
            if seen.insert(rec.place_id) {
                ids.push(rec.place_id);
            }
        }
        ids
    }

    pub fn migrate_from_presets(&mut self, presets: &[GamePreset]) -> bool {
        if self.migrated_from_presets {
            return false;
        }
        self.migrated_from_presets = true;
        if presets.is_empty() {
            return false;
        }

        for preset in presets {
            if let Ok(ParsedTarget::Direct(target)) = roblox::parse_target(&preset.target) {
                if target.private_server_link_code.is_some() || target.game_instance_id.is_some() {
                    self.upsert_favorite(
                        target.place_id,
                        None,
                        Some(VipLink {
                            label: preset.name.clone(),
                            target: preset.target.clone(),
                        }),
                    );
                } else {
                    self.upsert_favorite(target.place_id, Some(preset.name.clone()), None);
                }
            }
        }
        true
    }
}

fn upsert_vip_link_vec(links: &mut Vec<VipLink>, incoming: VipLink) {
    if let Some(existing) = links
        .iter_mut()
        .find(|l| l.label.eq_ignore_ascii_case(&incoming.label) || l.target == incoming.target)
    {
        *existing = incoming;
    } else {
        links.push(incoming);
    }
}

fn build_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(Policy::none())
        .build()
        .map_err(|_| "Failed to initialize HTTP client.".to_string())
}

pub fn fetch_game_name(place_id: u64) -> Result<String, String> {
    let universe_id = servers::resolve_universe_id(place_id)?;
    let client = build_client()?;
    let url = format!("https://games.roblox.com/v1/games?universeIds={universe_id}");
    let response = client
        .get(&url)
        .send()
        .map_err(|_| "Failed to reach games.roblox.com for game title.".to_string())?;

    if response.status() != StatusCode::OK {
        return Err(format!(
            "games.roblox.com returned HTTP {}.",
            response.status().as_u16()
        ));
    }

    let parsed: GamesDetailsResponse = response
        .json()
        .map_err(|_| "Unexpected game metadata response from Roblox.".to_string())?;

    parsed
        .data
        .into_iter()
        .find_map(|entry| entry.name)
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| "Roblox returned an empty game title.".to_string())
}

pub fn fetch_game_icon_pngs(place_ids: &[u64]) -> Result<HashMap<u64, Vec<u8>>, String> {
    let mut unique_ids = Vec::new();
    let mut seen = HashSet::new();
    for &id in place_ids {
        if id > 0 && seen.insert(id) {
            unique_ids.push(id);
        }
    }
    if unique_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let client = build_client()?;
    let mut pngs = HashMap::new();

    for chunk in unique_ids.chunks(50) {
        let ids_param = chunk
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let url =
            format!("{GAME_ICON_URL}?placeIds={ids_param}&size=150x150&format=Png&isCircular=false");

        let response = client
            .get(&url)
            .send()
            .map_err(|_| "Failed to connect to thumbnails.roblox.com.".to_string())?;

        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            if !pngs.is_empty() {
                break;
            }
            return Err("Rate limited fetching game icons (HTTP 429).".to_string());
        }
        if response.status() != StatusCode::OK {
            continue;
        }

        let Ok(parsed) = response.json::<ThumbnailResponse>() else {
            continue;
        };

        for entry in parsed.data {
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
                && bytes.len() <= MAX_ICON_PNG_BYTES
            {
                pngs.insert(entry.target_id, bytes.to_vec());
            }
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

#[cfg(test)]
mod tests {
    use super::{FavoritesData, MAX_RECENT_ENTRIES, VipLink};
    use crate::storage::GamePreset;

    #[test]
    fn favorites_json_round_trip() -> Result<(), String> {
        let mut data = FavoritesData::default();
        data.upsert_favorite(
            4483381587,
            Some("Baseplate".to_string()),
            Some(VipLink {
                label: "VIP Main".to_string(),
                target: "https://www.roblox.com/games/4483381587?privateServerLinkCode=123".to_string(),
            }),
        );
        data.record_recent(
            4483381587,
            "Baseplate".to_string(),
            "roblox://experiences/start?placeId=4483381587&gameInstanceId=abc12345".to_string(),
            Some("abc12345".to_string()),
        );
        data.migrated_from_presets = true;

        let json = serde_json::to_vec(&data).map_err(|e| e.to_string())?;
        let restored: FavoritesData =
            serde_json::from_slice(&json).map_err(|e| e.to_string())?;
        assert_eq!(restored, data);
        Ok(())
    }

    #[test]
    fn recents_deduplicate_and_cap_at_12() {
        let mut data = FavoritesData::default();
        for i in 1..=15u64 {
            data.record_recent(i, format!("Game {i}"), i.to_string(), None);
        }
        assert_eq!(data.recents.len(), MAX_RECENT_ENTRIES);
        assert_eq!(data.recents[0].place_id, 15);
        assert_eq!(data.recents[11].place_id, 4);

        // Re-recording an existing target moves it to the front without growing the list.
        data.record_recent(10, "Game 10".to_string(), "10".to_string(), None);
        assert_eq!(data.recents.len(), MAX_RECENT_ENTRIES);
        assert_eq!(data.recents[0].place_id, 10);
        assert_eq!(data.recents.iter().filter(|r| r.place_id == 10).count(), 1);
    }

    #[test]
    fn vip_links_add_update_and_remove() -> Result<(), String> {
        let mut data = FavoritesData::default();
        data.upsert_favorite(100, Some("Farm Game".to_string()), None);
        data.add_vip_link(
            100,
            "VIP Main".to_string(),
            "https://www.roblox.com/games/100?privateServerLinkCode=aaa".to_string(),
        )?;
        data.add_vip_link(
            100,
            "VIP Alt".to_string(),
            "https://www.roblox.com/games/100?privateServerLinkCode=bbb".to_string(),
        )?;
        assert_eq!(data.favorites[0].vip_links.len(), 2);

        // Updating by label replaces target instead of duplicating.
        data.add_vip_link(
            100,
            "vip main".to_string(),
            "https://www.roblox.com/games/100?privateServerLinkCode=ccc".to_string(),
        )?;
        assert_eq!(data.favorites[0].vip_links.len(), 2);
        assert!(data.favorites[0].vip_links[0].target.ends_with("ccc"));

        assert!(data.remove_vip_link(100, 0));
        assert_eq!(data.favorites[0].vip_links.len(), 1);
        assert_eq!(data.favorites[0].vip_links[0].label, "VIP Alt");
        Ok(())
    }

    #[test]
    fn one_time_preset_migration_handles_games_and_vip_links() {
        let presets = vec![
            GamePreset {
                name: "Baseplate".to_string(),
                target: "4483381587".to_string(),
            },
            GamePreset {
                name: "VIP Farm".to_string(),
                target: "https://www.roblox.com/games/4483381587/base?privateServerLinkCode=999"
                    .to_string(),
            },
        ];

        let mut data = FavoritesData::default();
        assert!(data.migrate_from_presets(&presets));
        assert!(data.migrated_from_presets);
        assert_eq!(data.favorites.len(), 1);
        assert_eq!(data.favorites[0].place_id, 4483381587);
        assert_eq!(data.favorites[0].name, "Baseplate");
        assert_eq!(data.favorites[0].vip_links.len(), 1);
        assert_eq!(data.favorites[0].vip_links[0].label, "VIP Farm");

        // Second call is a no-op.
        assert!(!data.migrate_from_presets(&presets));
    }
}
