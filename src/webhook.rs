use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::blocking::Client;
use reqwest::header::CONTENT_TYPE;
use reqwest::redirect::Policy;
use serde_json::{Value, json};

use crate::crypto;

const DISCORD_WEBHOOK_PREFIX: &str = "https://discord.com/api/webhooks/";
const COLOR_BLUE: u32 = 0x0A84FF;
const COLOR_RED: u32 = 0xFF453A;
const COLOR_AMBER: u32 = 0xFF9F0A;
const COLOR_GREEN: u32 = 0x30D158;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookEvent {
    Test,
    SessionInvalid {
        account_label: String,
        reason: String,
    },
    LaunchFailed {
        account_label: String,
        place_id: u64,
        reason: String,
    },
    UnexpectedDrop {
        account_label: String,
        place_id: u64,
        exit_code: Option<i32>,
        duration: String,
    },
    AutoRejoinExecuted {
        account_label: String,
        place_id: u64,
        mode_label: String,
    },
}

pub fn validate_webhook_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a Discord webhook URL.".to_string());
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('@')
        || trimmed.contains('\\')
    {
        return Err("Webhook URL contains invalid characters.".to_string());
    }

    let Some(rest) = trimmed.strip_prefix(DISCORD_WEBHOOK_PREFIX) else {
        return Err(
            "Webhook URL must start with https://discord.com/api/webhooks/".to_string(),
        );
    };

    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() != 2 {
        return Err("Webhook URL must have the format .../api/webhooks/<id>/<token>.".to_string());
    }

    let (id, token) = (parts[0], parts[1]);
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Discord webhook ID must be numeric.".to_string());
    }
    if token.len() < 10
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("Discord webhook token format is invalid.".to_string());
    }

    Ok(format!("{DISCORD_WEBHOOK_PREFIX}{id}/{token}"))
}

fn webhook_file_path() -> Result<PathBuf, String> {
    let appdata = std::env::var_os("APPDATA")
        .ok_or_else(|| "APPDATA environment variable is not set.".to_string())?;
    Ok(PathBuf::from(appdata).join("MultiAcc").join("webhook.dat"))
}

pub fn save_webhook_url(url: &str) -> Result<(), String> {
    let validated = validate_webhook_url(url)?;
    let path = webhook_file_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create storage directory: {err}"))?;
    }
    let ciphertext = crypto::encrypt(validated.as_bytes())?;
    fs::write(&path, &ciphertext)
        .map_err(|err| format!("Failed to save encrypted webhook file: {err}"))
}

pub fn load_webhook_url() -> Result<Option<String>, String> {
    let path = webhook_file_path()?;
    let ciphertext = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("Failed to read webhook file: {err}")),
    };
    let plaintext = crypto::decrypt(&ciphertext)?;
    let raw = String::from_utf8(plaintext)
        .map_err(|_| "Stored webhook data is corrupted.".to_string())?;
    let validated = validate_webhook_url(&raw)?;
    Ok(Some(validated))
}

pub fn delete_webhook_url() -> Result<(), String> {
    let path = webhook_file_path()?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("Failed to delete webhook file: {err}")),
    }
}

fn sanitize_embed_text(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = collapsed.to_ascii_lowercase();
    if lower.contains(".roblosecurity")
        || lower.contains("warning:-do-not-share")
        || lower.contains("rbx-authentication-ticket")
        || lower.contains("x-csrf-token")
        || lower.contains("privateserverlinkcode")
        || lower.contains("authorization:")
    {
        return "[redacted]".to_string();
    }
    collapsed.chars().take(max_chars).collect()
}

pub fn build_embed_payload(event: &WebhookEvent) -> Value {
    let embed = match event {
        WebhookEvent::Test => json!({
            "title": "MultiAcc Webhook Test",
            "description": "Discord alerts are configured and ready.",
            "color": COLOR_BLUE,
        }),
        WebhookEvent::SessionInvalid {
            account_label,
            reason,
        } => {
            let acct = sanitize_embed_text(account_label, 64);
            let msg = sanitize_embed_text(reason, 180);
            json!({
                "title": "Session / Account Alert",
                "description": msg,
                "color": COLOR_RED,
                "fields": [
                    { "name": "Account", "value": acct, "inline": true }
                ],
            })
        }
        WebhookEvent::LaunchFailed {
            account_label,
            place_id,
            reason,
        } => {
            let acct = sanitize_embed_text(account_label, 64);
            let msg = sanitize_embed_text(reason, 180);
            let place = if *place_id > 0 {
                place_id.to_string()
            } else {
                "Unresolved".to_string()
            };
            json!({
                "title": "Launch Failed",
                "description": msg,
                "color": COLOR_AMBER,
                "fields": [
                    { "name": "Account", "value": acct, "inline": true },
                    { "name": "PlaceId", "value": place, "inline": true }
                ],
            })
        }
        WebhookEvent::UnexpectedDrop {
            account_label,
            place_id,
            exit_code,
            duration,
        } => {
            let acct = sanitize_embed_text(account_label, 64);
            let dur = sanitize_embed_text(duration, 32);
            let code_str = match exit_code {
                Some(c) => c.to_string(),
                None => "Unknown".to_string(),
            };
            json!({
                "title": "Unexpected Client Drop",
                "color": COLOR_RED,
                "fields": [
                    { "name": "Account", "value": acct, "inline": true },
                    { "name": "PlaceId", "value": place_id.to_string(), "inline": true },
                    { "name": "Duration", "value": dur, "inline": true },
                    { "name": "Exit Code", "value": code_str, "inline": true }
                ],
            })
        }
        WebhookEvent::AutoRejoinExecuted {
            account_label,
            place_id,
            mode_label,
        } => {
            let acct = sanitize_embed_text(account_label, 64);
            let mode = sanitize_embed_text(mode_label, 32);
            json!({
                "title": "Auto Rejoin Executed",
                "color": COLOR_GREEN,
                "fields": [
                    { "name": "Account", "value": acct, "inline": true },
                    { "name": "PlaceId", "value": place_id.to_string(), "inline": true },
                    { "name": "Mode", "value": mode, "inline": true }
                ],
            })
        }
    };

    json!({
        "username": "MultiAcc",
        "embeds": [embed],
    })
}

pub fn send_webhook(webhook_url: &str, event: &WebhookEvent) -> Result<(), String> {
    let url = validate_webhook_url(webhook_url)?;
    let client = Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(Policy::none())
        .build()
        .map_err(|_| "Failed to initialize HTTP client for Discord webhook.".to_string())?;

    let payload = build_embed_payload(event);
    let response = client
        .post(&url)
        .header(CONTENT_TYPE, "application/json")
        .json(&payload)
        .send()
        .map_err(|err| {
            if err.is_timeout() {
                "Discord webhook request timed out.".to_string()
            } else {
                "Failed to reach discord.com for webhook alert.".to_string()
            }
        })?;

    match response.status() {
        StatusCode::OK | StatusCode::NO_CONTENT => Ok(()),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
            Err("Discord rejected the webhook URL (invalid or deleted).".to_string())
        }
        StatusCode::TOO_MANY_REQUESTS => {
            Err("Discord rate-limited webhook requests (HTTP 429).".to_string())
        }
        status => Err(format!(
            "Discord webhook returned HTTP {}.",
            status.as_u16()
        )),
    }
}

pub fn send_webhook_async(webhook_url: String, event: WebhookEvent) {
    thread::spawn(move || {
        let _ = send_webhook(&webhook_url, &event);
    });
}

#[cfg(test)]
mod tests {
    use super::{
        COLOR_AMBER, COLOR_BLUE, COLOR_GREEN, COLOR_RED, WebhookEvent, build_embed_payload,
        validate_webhook_url,
    };

    #[test]
    fn validate_webhook_url_accepts_discord_and_rejects_others() -> Result<(), String> {
        let valid = "https://discord.com/api/webhooks/123456789012345678/AbCdEfGhIj_KlMnOpQr-12345";
        assert_eq!(validate_webhook_url(&format!("  {valid}  "))?, valid);

        assert!(validate_webhook_url("").is_err());
        assert!(
            validate_webhook_url(
                "http://discord.com/api/webhooks/123456789012345678/AbCdEfGhIj_KlMnOpQr"
            )
            .is_err()
        );
        assert!(
            validate_webhook_url(
                "https://evil.com/api/webhooks/123456789012345678/AbCdEfGhIj_KlMnOpQr"
            )
            .is_err()
        );
        assert!(
            validate_webhook_url(
                "https://discord.com.evil.com/api/webhooks/123456789012345678/AbCdEfGhIj_KlMnOpQr"
            )
            .is_err()
        );
        assert!(
            validate_webhook_url("https://discord.com/api/webhooks/notnumeric/AbCdEfGhIj_KlMnOpQr")
                .is_err()
        );
        assert!(validate_webhook_url("https://discord.com/api/webhooks/12345/short").is_err());
        assert!(
            validate_webhook_url(
                "https://discord.com/api/webhooks/12345/AbCdEfGhIj_KlMnOpQr?wait=true"
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn build_embed_payload_covers_all_event_variants() {
        let test_payload = build_embed_payload(&WebhookEvent::Test);
        assert_eq!(test_payload["username"], "MultiAcc");
        assert_eq!(test_payload["embeds"][0]["color"], COLOR_BLUE);

        let invalid_payload = build_embed_payload(&WebhookEvent::SessionInvalid {
            account_label: "Account #1".to_string(),
            reason: "Session expired or human check required.".to_string(),
        });
        assert_eq!(invalid_payload["embeds"][0]["color"], COLOR_RED);
        assert_eq!(invalid_payload["embeds"][0]["fields"][0]["value"], "Account #1");

        let redacted_payload = build_embed_payload(&WebhookEvent::SessionInvalid {
            account_label: "Account #1".to_string(),
            reason: "_|WARNING:-DO-NOT-SHARE-THIS|--secret".to_string(),
        });
        assert_eq!(redacted_payload["embeds"][0]["description"], "[redacted]");

        let fail_payload = build_embed_payload(&WebhookEvent::LaunchFailed {
            account_label: "alt1".to_string(),
            place_id: 4483381587,
            reason: "Failed to start client.".to_string(),
        });
        assert_eq!(fail_payload["embeds"][0]["color"], COLOR_AMBER);
        assert_eq!(fail_payload["embeds"][0]["fields"][1]["value"], "4483381587");

        let drop_payload = build_embed_payload(&WebhookEvent::UnexpectedDrop {
            account_label: "Account #2".to_string(),
            place_id: 2753915549,
            exit_code: Some(-1073741819),
            duration: "8m 12s".to_string(),
        });
        assert_eq!(drop_payload["embeds"][0]["color"], COLOR_RED);
        assert_eq!(drop_payload["embeds"][0]["fields"][2]["value"], "8m 12s");
        assert_eq!(drop_payload["embeds"][0]["fields"][3]["value"], "-1073741819");

        let rejoin_payload = build_embed_payload(&WebhookEvent::AutoRejoinExecuted {
            account_label: "Account #1".to_string(),
            place_id: 2753915549,
            mode_label: "On Disconnect".to_string(),
        });
        assert_eq!(rejoin_payload["embeds"][0]["color"], COLOR_GREEN);
        assert_eq!(rejoin_payload["embeds"][0]["fields"][2]["value"], "On Disconnect");
    }
}
