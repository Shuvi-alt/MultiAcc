# MultiAcc

A lightweight, 100% local multi-account Roblox launcher for Windows built in Rust with `eframe`/`egui` and a minimalist Apple Dark Mode UI.

## Features

- **True Multi-Instance Lock:** Holds both `ROBLOX_singletonMutex` and `ROBLOX_singletonEvent` via Win32 `CreateMutexW` so multiple Roblox clients stay open simultaneously.
- **Direct Client Launching & Version Manager:** Auto-detects `RobloxPlayerBeta.exe` across Froststrap, Voidstrap, Bloxstrap, Fishstrap, and Roblox, supports custom executable paths, and includes a side-by-side portable WindowsPlayer downloader (`clientsettings.roblox.com` + `setup.rbxcdn.com`).
- **Universal Link Support:** Accepts raw `PlaceId`, `/games/<id>` URLs, classic `?privateServerLinkCode=` links, `/share?code=...` invite links, `roblox://experiences/start?...` deep links, `roblox-player:` URIs, and specific server `JobId`s.
- **Staggered Bulk Launch & Auto Rejoin:** Multi-select accounts with configurable stagger delay (`5s–20s`), pre-launch playability checks, and a background Auto Rejoin AFK monitor (`On Disconnect` or `Timer`).
- **Server Finder, Favorites & Recents:** Discover public servers (`Best Fit`, `Fullest`, `Emptiest`, `Low Ping`, `Random`) with a 60s in-memory cache; save favorite games with official icons, multiple named VIP links, and recent servers.
- **Window Management, Isolation & Resource Limits:** Pure Win32 Roblox window actions (`Arrange Grid`, `Bring Front`, `Minimize All`), idle-only local cache/log cleanup, and per-instance CPU priority, Soft RAM Trim, and Job Object CPU/RAM caps.
- **Account Health & Social Tools (Strictly On-Demand):** One-click session & moderation status check (`All good`, `Warning`, `Banned`, `Terms`, `Human check`), Join Friends, Follow by Username, and Mesh/Star friend connector with pacing and automatic stop on `429` or `rblx-challenge-id`.
- **Session History, Drop Report & Optional Discord Alerts:** Tracks spawned client exit codes locally in `%AppData%\MultiAcc\history.jsonl`, surfaces unexpected drops, supports `Streamer Mode` masking, and offers opt-in Discord webhook notifications.

## Security & Privacy Guarantees

- **Zero Telemetry & Official Domains Only:** No third-party servers, mirrors, or analytics. Network calls are restricted to official Roblox domains (`auth.roblox.com`, `users.roblox.com`, `games.roblox.com`, `presence.roblox.com`, `thumbnails.roblox.com`, `tr.rbxcdn.com`, `clientsettings.roblox.com`, `setup.rbxcdn.com`, `apis.roblox.com`, `usermoderation.roblox.com`, `friends.roblox.com`), plus one strictly opt-in user-configured exception for `https://discord.com/api/webhooks/` (disabled by default).
- **Local Windows DPAPI Encryption:** `.ROBLOSECURITY` cookies (`%AppData%\MultiAcc\accounts.dat`) and the optional Discord webhook URL (`%AppData%\MultiAcc\webhook.dat`) are encrypted at rest using Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`), never written in plaintext, and never logged.
- **Strict Cookie Isolation:** `.ROBLOSECURITY` cookies are never sent to `thumbnails.roblox.com`, `tr.rbxcdn.com`, `clientsettings.roblox.com`, `setup.rbxcdn.com`, or Discord. Discord payloads never contain cookies, auth tickets, CSRF tokens, or private server link codes.
- **Zero Injection or Memory Tampering:** No memory reading/writing on `RobloxPlayerBeta.exe`, no DLL injection, and no modification of Roblox client files. Launches use official Roblox Auth Tickets (`/v1/authentication-ticket`).

## Build & Run (Windows)

### Prerequisites
- Windows 10 or Windows 11
- Stable [Rust toolchain](https://rustup.rs/) (MSVC target)

### Commands

Run unit tests and linter:
```powershell
cargo test
cargo clippy -- -D warnings
```

Build the optimized release executable (hides the console window via `windows_subsystem = "windows"`):
```powershell
cargo build --release
```

The compiled binary is written to:
```text
target\release\multiacc.exe
```

For development with console output visible:
```powershell
cargo run
```

## Usage Notes

- Close all existing Roblox instances before launching MultiAcc so the multi-instance mutexes are acquired cleanly (`Active` badge in the title bar).
- Test with disposable alt accounts before adding main accounts.
- Do not click **Log Out** in the browser session where you copied `.ROBLOSECURITY`, as that invalidates the session cookie on Roblox.
