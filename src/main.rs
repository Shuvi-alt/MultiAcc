#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod crypto;
mod downloader;
mod favorites;
mod friends;
mod history;
mod isolation;
mod limits;
mod mutex;
mod roblox;
mod servers;
mod storage;
mod theme;
mod webhook;
#[path = "windows.rs"]
mod window_mgr;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, ColorImage, CornerRadius, FontId, Frame, Id, Margin, Pos2, RichText, Shape, Stroke,
    TextureHandle, TextureOptions, Vec2,
};
use downloader::{DownloadEvent, InstalledVersion};
use favorites::{FavoritesData, VipLink};
use friends::{FriendGraphMode, FriendInfo, FriendPairOutcome, PlayerLookupResult};
use history::{MAX_HISTORY_ENTRIES, SessionOutcome, SessionRecord};
use isolation::CleanupOutcome;
use limits::{
    CpuPriority, MAX_CPU_CAP_PERCENT, MAX_MEMORY_LIMIT_MB, MIN_CPU_CAP_PERCENT,
    MIN_MEMORY_LIMIT_MB, MemoryLimitMode, ResourceLimits,
};
use mutex::SingletonGuard;
use roblox::{
    LaunchOutcome, LaunchTarget, ModerationStatus, ParsedTarget, PresenceStatus, ResolvedClient,
    ValidatedUser,
};
use servers::{PublicServer, ServerFindMode};
use storage::{
    AccountRecord, AppTheme, ClientSelection, MAX_BULK_DELAY_SECS, MAX_REJOIN_INTERVAL_MINS,
    MIN_BULK_DELAY_SECS, MIN_REJOIN_INTERVAL_MINS, RejoinMode, Settings,
};
use webhook::WebhookEvent;

const LAUNCH_COOLDOWN: Duration = Duration::from_secs(4);
const BULK_CANCEL_TICK: Duration = Duration::from_millis(200);
const PRESENCE_REFRESH_INTERVAL: Duration = Duration::from_secs(180);
const MANUAL_REFRESH_COOLDOWN: Duration = Duration::from_secs(5);
const CHECK_COOLDOWN: Duration = Duration::from_secs(10);
const CHECK_ACCOUNT_PAUSE: Duration = Duration::from_millis(500);
const FOLLOW_LOOKUP_COOLDOWN: Duration = Duration::from_secs(5);
const FRIENDS_LOAD_COOLDOWN: Duration = Duration::from_secs(10);
const MIN_MAKE_FRIENDS_DELAY_SECS: u64 = 5;
const MAX_MAKE_FRIENDS_DELAY_SECS: u64 = 30;
const DEFAULT_MAKE_FRIENDS_DELAY_SECS: u64 = 10;
const MAKE_FRIENDS_CANCEL_TICK: Duration = Duration::from_millis(250);
const SERVER_CACHE_TTL: Duration = Duration::from_secs(60);
const REJOIN_SLEEP_TICK: Duration = Duration::from_millis(250);
const REJOIN_LOCAL_CHECK_INTERVAL: Duration = Duration::from_secs(5);
const REJOIN_PRESENCE_POLL: Duration = Duration::from_secs(30);
const REJOIN_LOG_GRACE_PERIOD: Duration = Duration::from_secs(30);
const REJOIN_GRACE_PERIOD: Duration = Duration::from_secs(60);
const REJOIN_ACCOUNT_COOLDOWN: Duration = Duration::from_secs(60);
const REJOIN_REPLACE_WAIT: Duration = Duration::from_secs(1);
const LOG_TAIL_MAX_BYTES: u64 = 32 * 1024;
const ACTIVE_SESSION_POLL_INTERVAL: Duration = Duration::from_secs(1);
const LOG_MATCH_INITIAL_DELAY: Duration = Duration::from_secs(2);
const TRAY_HIDE_GRACE: Duration = Duration::from_secs(3);
const TRAY_STARTUP_GRACE: Duration = Duration::from_secs(20);

fn load_app_icon() -> Option<egui::IconData> {
    let bytes = include_bytes!("../assets/icon.png");
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png).ok()?;
    let src = img.to_rgba8();
    let (sw, sh) = src.dimensions();

    // Premultiply alpha before Lanczos3 downscaling to keep diagonal edges crisp and halo-free.
    let mut premul = image::RgbaImage::new(sw, sh);
    for (p_src, p_dst) in src.pixels().zip(premul.pixels_mut()) {
        let a = p_src[3] as f32 / 255.0;
        *p_dst = image::Rgba([
            (p_src[0] as f32 * a).round().clamp(0.0, 255.0) as u8,
            (p_src[1] as f32 * a).round().clamp(0.0, 255.0) as u8,
            (p_src[2] as f32 * a).round().clamp(0.0, 255.0) as u8,
            p_src[3],
        ]);
    }
    let mut resized =
        image::imageops::resize(&premul, 128, 128, image::imageops::FilterType::Lanczos3);
    for px in resized.pixels_mut() {
        let a = px[3];
        if a == 0 {
            *px = image::Rgba([0, 0, 0, 0]);
        } else if a < 255 {
            let af = a as f32 / 255.0;
            px[0] = (px[0] as f32 / af).round().clamp(0.0, 255.0) as u8;
            px[1] = (px[1] as f32 / af).round().clamp(0.0, 255.0) as u8;
            px[2] = (px[2] as f32 / af).round().clamp(0.0, 255.0) as u8;
        }
    }

    let (width, height) = resized.dimensions();
    Some(egui::IconData {
        rgba: resized.into_raw(),
        width,
        height,
    })
}

fn main() -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default()
        .with_decorations(false)
        .with_transparent(false)
        .with_inner_size([700.0, 580.0])
        .with_min_inner_size([620.0, 500.0])
        .with_resizable(true);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "MultiAcc",
        options,
        Box::new(|cc| {
            let app = MultiAccApp::new();
            theme::apply(&cc.egui_ctx, app.settings.theme);
            Ok(Box::new(app))
        }),
    )
}

struct ValidationMessage {
    result: Result<ValidatedUser, String>,
    cookie: String,
}

struct LaunchMessage {
    user_id: u64,
    username: String,
    raw_input: String,
    cleaned_items: Option<usize>,
    resolved_target: Option<LaunchTarget>,
    result: Result<LaunchOutcome, String>,
}

enum BulkLaunchEvent {
    ResolvingShareLink,
    TargetResolved {
        raw_input: String,
        target: LaunchTarget,
    },
    CheckingAccess {
        total: usize,
    },
    AccessWarning(String),
    AccessDenied {
        user_id: u64,
        username: String,
        status: String,
    },
    IsolationCleaned {
        items: usize,
    },
    Launching {
        step: usize,
        total: usize,
        user_id: u64,
        username: String,
    },
    AccountLaunched {
        user_id: u64,
        username: String,
        place_id: u64,
        child: Option<std::process::Child>,
    },
    Waiting {
        secs: u64,
        remaining_accounts: usize,
        total: usize,
    },
    AccountError {
        user_id: u64,
        username: String,
        place_id: u64,
        error: String,
    },
    Completed {
        launched: usize,
        failed: usize,
        total: usize,
    },
    Canceled {
        launched: usize,
        total: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionState {
    Unknown,
    Checking,
    Valid,
    Invalid,
}

enum SessionCheckEvent {
    Checking(u64),
    Result {
        user_id: u64,
        state: SessionState,
        moderation: Option<ModerationStatus>,
    },
    Done {
        valid: usize,
        invalid: usize,
        unknown: usize,
        issues: usize,
        stopped_early: Option<String>,
    },
}

enum RejoinEvent {
    ResolvingShareLink,
    ShareLinkResolved {
        raw_input: String,
        result: Result<LaunchTarget, String>,
    },
    PresenceUpdate(HashMap<u64, PresenceStatus>),
    SessionReplaced(SessionRecord),
    SessionExited(SessionRecord),
    Relaunching {
        user_id: u64,
        username: String,
    },
    Relaunched {
        user_id: u64,
        username: String,
        place_id: u64,
    },
    NextTimerTick {
        remaining_secs: u64,
    },
    AccountInvalid {
        user_id: u64,
        username: String,
    },
    AccountError {
        user_id: u64,
        username: String,
        place_id: u64,
        error: String,
    },
    Stopped {
        reason: Option<String>,
        error: bool,
    },
}

struct ActiveRejoin {
    rx: Receiver<RejoinEvent>,
    stop_flag: Arc<AtomicBool>,
    mode: RejoinMode,
    monitored_count: usize,
    rejoin_count: usize,
    next_timer_secs: Option<u64>,
}

struct MonitoredAccount {
    user_id: u64,
    username: String,
    cookie: String,
    browser_tracker_id: String,
    offline_streak: u8,
    grace_until: Instant,
    last_rejoin_at: Option<Instant>,
}

struct ServerListCache {
    place_id: u64,
    servers: Vec<PublicServer>,
    fetched_at: Instant,
}

struct ServerFindMessage {
    place_id: u64,
    group_size: usize,
    mode: ServerFindMode,
    result: Result<Vec<PublicServer>, String>,
}

struct GameMetaResult {
    names: HashMap<u64, String>,
    icons: HashMap<u64, DecodedAvatar>,
}

struct FriendsLoadMessage {
    user_id: u64,
    username: String,
    result: Result<Vec<FriendInfo>, String>,
}

struct PlayerLookupMessage {
    lookup_user_id: u64,
    lookup_username: String,
    result: Result<PlayerLookupResult, String>,
}

enum MakeFriendsEvent {
    Connecting {
        step: usize,
        total: usize,
        from_id: u64,
        from_name: String,
        to_id: u64,
        to_name: String,
    },
    Waiting {
        secs: u64,
        remaining_pairs: usize,
        total: usize,
    },
    StoppedError {
        reason: String,
        is_challenge_or_auth: bool,
        is_rate_limit: bool,
    },
    Completed {
        connected: usize,
        already: usize,
        total: usize,
    },
    Canceled {
        done: usize,
        total: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FavoritesTab {
    Favorites,
    Recents,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryFilter {
    All,
    DropsOnly,
}

struct ActiveSession {
    account_id: u64,
    username: String,
    place_id: u64,
    started_at: u64,
    started_ms: Option<i64>,
    started_instant: Instant,
    child: std::process::Child,
    seen_visible_window: bool,
    hidden_since: Option<Instant>,
    log_path: Option<PathBuf>,
}

#[derive(Default)]
struct SharedSessionState {
    sessions: Vec<ActiveSession>,
    recently_exited: HashMap<u64, Instant>,
}

struct PresenceFetchResult {
    map: Result<HashMap<u64, PresenceStatus>, String>,
    invalid_accounts: Vec<(u64, String)>,
}

struct DecodedAvatar {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

enum Feedback {
    Info(String),
    Success(String),
    Error(String),
}

struct MultiAccApp {
    singleton: SingletonGuard,
    accounts: Vec<AccountRecord>,
    settings: Settings,
    favorites: FavoritesData,
    resolved_client: Result<ResolvedClient, String>,
    installed_versions: Vec<InstalledVersion>,
    selected_ids: HashSet<u64>,
    avatars: HashMap<u64, TextureHandle>,
    game_icons: HashMap<u64, TextureHandle>,
    presence: HashMap<u64, PresenceStatus>,
    session_states: HashMap<u64, SessionState>,
    moderation: HashMap<u64, ModerationStatus>,
    cookie_input: String,
    target_input: String,
    custom_exe_input: String,
    fav_vip_label_input: String,
    fav_vip_target_input: String,
    follow_username_input: String,
    webhook_url: Option<String>,
    webhook_input: String,
    adding_vip_for_place: Option<u64>,
    show_add_drawer: bool,
    show_client_drawer: bool,
    show_favorites_drawer: bool,
    favorites_tab: FavoritesTab,
    show_save_vip_drawer: bool,
    show_servers_drawer: bool,
    show_friends_drawer: bool,
    show_history_drawer: bool,
    show_alerts_drawer: bool,
    history_filter: HistoryFilter,
    active_sessions: Arc<Mutex<SharedSessionState>>,
    seen_visible_roblox_pids: HashMap<u32, Option<i64>>,
    hidden_roblox_pids: HashMap<u32, (Instant, Option<i64>)>,
    history_records: Vec<SessionRecord>,
    last_session_poll: Instant,
    auto_rejoin_resolving: bool,
    resolved_target_cache: Option<(String, LaunchTarget)>,
    friends_account_id: Option<u64>,
    friends_list: Vec<FriendInfo>,
    friends_loaded_for: Option<u64>,
    friend_graph_mode: FriendGraphMode,
    friend_star_center_id: Option<u64>,
    make_friends_delay_secs: u64,
    make_friends_progress: Option<String>,
    server_cache: Option<ServerListCache>,
    server_results_place_id: Option<u64>,
    server_results: Vec<PublicServer>,
    confirm_remove_id: Option<u64>,
    pending_validation: Option<Receiver<ValidationMessage>>,
    pending_launch: Option<Receiver<LaunchMessage>>,
    pending_bulk_launch: Option<Receiver<BulkLaunchEvent>>,
    pending_session_check: Option<Receiver<SessionCheckEvent>>,
    pending_download: Option<Receiver<DownloadEvent>>,
    pending_cleanup: Option<Receiver<Result<CleanupOutcome, String>>>,
    pending_server_find: Option<Receiver<ServerFindMessage>>,
    pending_game_meta: Option<Receiver<GameMetaResult>>,
    pending_friends_load: Option<Receiver<FriendsLoadMessage>>,
    pending_player_lookup: Option<Receiver<PlayerLookupMessage>>,
    pending_make_friends: Option<Receiver<MakeFriendsEvent>>,
    pending_webhook_test: Option<Receiver<Result<(), String>>>,
    make_friends_cancel_flag: Option<Arc<AtomicBool>>,
    download_cancel_flag: Option<Arc<AtomicBool>>,
    download_progress: Option<(String, f32)>,
    active_rejoin: Option<ActiveRejoin>,
    bulk_cancel_flag: Option<Arc<AtomicBool>>,
    pending_avatars: Option<Receiver<Result<HashMap<u64, DecodedAvatar>, String>>>,
    pending_presence: Option<Receiver<PresenceFetchResult>>,
    launching_user_id: Option<u64>,
    last_launch_at: Option<Instant>,
    last_presence_refresh: Option<Instant>,
    last_manual_refresh_at: Option<Instant>,
    last_check_at: Option<Instant>,
    last_friends_load_at: Option<Instant>,
    last_follow_lookup_at: Option<Instant>,
    bulk_saw_session_error: bool,
    initial_fetch_started: bool,
    feedback: Option<Feedback>,
}

impl MultiAccApp {
    fn new() -> Self {
        let (mut accounts, mut feedback) = match storage::load_accounts() {
            Ok(list) => (list, None),
            Err(err) => (Vec::new(), Some(Feedback::Error(err))),
        };
        accounts.sort_by_key(|a| !a.pinned);

        let settings = match storage::load_settings() {
            Ok(s) => s,
            Err(err) => {
                if feedback.is_none() {
                    feedback = Some(Feedback::Error(err));
                }
                Settings::default()
            }
        };

        let mut favorites = match favorites::load_favorites() {
            Ok(f) => f,
            Err(err) => {
                if feedback.is_none() {
                    feedback = Some(Feedback::Error(err));
                }
                FavoritesData::default()
            }
        };
        if favorites.migrate_from_presets(&settings.presets) {
            let _ = favorites::save_favorites(&favorites);
        }

        let installed_versions = downloader::list_installed_versions();
        let history_records = history::load_recent_records(MAX_HISTORY_ENTRIES);
        let webhook_url = match webhook::load_webhook_url() {
            Ok(url) => url,
            Err(err) => {
                if feedback.is_none() {
                    feedback = Some(Feedback::Error(err));
                }
                None
            }
        };
        let resolved_client = roblox::resolve_roblox_client(
            &settings.selected_client,
            settings.custom_roblox_exe.as_deref(),
        );
        let custom_exe_input = settings.custom_roblox_exe.clone().unwrap_or_default();
        let show_add_drawer = accounts.is_empty();

        Self {
            singleton: SingletonGuard::acquire(),
            accounts,
            settings,
            favorites,
            resolved_client,
            installed_versions,
            selected_ids: HashSet::new(),
            avatars: HashMap::new(),
            game_icons: HashMap::new(),
            presence: HashMap::new(),
            session_states: HashMap::new(),
            moderation: HashMap::new(),
            cookie_input: String::new(),
            target_input: String::new(),
            custom_exe_input,
            fav_vip_label_input: String::new(),
            fav_vip_target_input: String::new(),
            follow_username_input: String::new(),
            webhook_url,
            webhook_input: String::new(),
            adding_vip_for_place: None,
            show_add_drawer,
            show_client_drawer: false,
            show_favorites_drawer: false,
            favorites_tab: FavoritesTab::Favorites,
            show_save_vip_drawer: false,
            show_servers_drawer: false,
            show_friends_drawer: false,
            show_history_drawer: false,
            show_alerts_drawer: false,
            history_filter: HistoryFilter::All,
            active_sessions: Arc::new(Mutex::new(SharedSessionState::default())),
            seen_visible_roblox_pids: HashMap::new(),
            hidden_roblox_pids: HashMap::new(),
            history_records,
            last_session_poll: Instant::now(),
            auto_rejoin_resolving: false,
            resolved_target_cache: None,
            friends_account_id: None,
            friends_list: Vec::new(),
            friends_loaded_for: None,
            friend_graph_mode: FriendGraphMode::Mesh,
            friend_star_center_id: None,
            make_friends_delay_secs: DEFAULT_MAKE_FRIENDS_DELAY_SECS,
            make_friends_progress: None,
            server_cache: None,
            server_results_place_id: None,
            server_results: Vec::new(),
            confirm_remove_id: None,
            pending_validation: None,
            pending_launch: None,
            pending_bulk_launch: None,
            pending_session_check: None,
            pending_download: None,
            pending_cleanup: None,
            pending_server_find: None,
            pending_game_meta: None,
            pending_friends_load: None,
            pending_player_lookup: None,
            pending_make_friends: None,
            pending_webhook_test: None,
            make_friends_cancel_flag: None,
            download_cancel_flag: None,
            download_progress: None,
            active_rejoin: None,
            bulk_cancel_flag: None,
            pending_avatars: None,
            pending_presence: None,
            launching_user_id: None,
            last_launch_at: None,
            last_presence_refresh: None,
            last_manual_refresh_at: None,
            last_check_at: None,
            last_friends_load_at: None,
            last_follow_lookup_at: None,
            bulk_saw_session_error: false,
            initial_fetch_started: false,
            feedback,
        }
    }

    fn sort_accounts_pinned_first(&mut self) {
        self.accounts.sort_by_key(|a| !a.pinned);
    }

    fn account_status_label(&self, user_id: u64, fallback_username: &str) -> String {
        if self.settings.streamer_mode {
            match self.accounts.iter().position(|a| a.user_id == user_id) {
                Some(idx) => format!("Account #{}", idx + 1),
                None => "Account".to_string(),
            }
        } else {
            fallback_username.to_string()
        }
    }

    fn account_label_by_id(&self, user_id: u64) -> String {
        let fallback = self
            .accounts
            .iter()
            .find(|a| a.user_id == user_id)
            .map(|a| a.username.as_str())
            .unwrap_or("Account");
        self.account_status_label(user_id, fallback)
    }

    fn dispatch_webhook(&self, event: WebhookEvent) {
        if !self.settings.webhook_enabled {
            return;
        }
        if let Some(url) = &self.webhook_url {
            webhook::send_webhook_async(url.clone(), event);
        }
    }

    fn mark_account_invalid(&mut self, user_id: u64, fallback_username: &str, reason: &str) {
        let was_invalid = self.session_states.get(&user_id).copied() == Some(SessionState::Invalid);
        self.session_states.insert(user_id, SessionState::Invalid);
        if !was_invalid {
            let label = self.account_status_label(user_id, fallback_username);
            self.dispatch_webhook(WebhookEvent::SessionInvalid {
                account_label: label,
                reason: reason.to_string(),
            });
        }
    }

    fn toggle_webhook_enabled(&mut self) {
        let mut updated = self.settings.clone();
        updated.webhook_enabled = !updated.webhook_enabled;
        match storage::save_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
                let msg = if self.settings.webhook_enabled {
                    "Discord webhook alerts enabled."
                } else {
                    "Discord webhook alerts disabled."
                };
                self.feedback = Some(Feedback::Info(msg.to_string()));
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn save_webhook_config(&mut self) {
        let validated = match webhook::validate_webhook_url(&self.webhook_input) {
            Ok(url) => url,
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
                return;
            }
        };
        if let Err(err) = webhook::save_webhook_url(&validated) {
            self.feedback = Some(Feedback::Error(err));
            return;
        }
        self.webhook_url = Some(validated);
        self.webhook_input.clear();
        if !self.settings.webhook_enabled {
            let mut updated = self.settings.clone();
            updated.webhook_enabled = true;
            if storage::save_settings(&updated).is_ok() {
                self.settings = updated;
            }
        }
        self.feedback = Some(Feedback::Success(
            "Saved encrypted Discord webhook URL.".to_string(),
        ));
    }

    fn clear_webhook_config(&mut self) {
        if let Err(err) = webhook::delete_webhook_url() {
            self.feedback = Some(Feedback::Error(err));
            return;
        }
        self.webhook_url = None;
        self.webhook_input.clear();
        if self.settings.webhook_enabled {
            let mut updated = self.settings.clone();
            updated.webhook_enabled = false;
            if storage::save_settings(&updated).is_ok() {
                self.settings = updated;
            }
        }
        self.feedback = Some(Feedback::Info("Cleared Discord webhook URL.".to_string()));
    }

    fn start_webhook_test(&mut self, ctx: &egui::Context) {
        if self.pending_webhook_test.is_some() {
            return;
        }
        let Some(url) = self.webhook_url.clone() else {
            self.feedback = Some(Feedback::Error(
                "Save a Discord webhook URL first.".to_string(),
            ));
            return;
        };
        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        self.pending_webhook_test = Some(rx);
        self.feedback = Some(Feedback::Info("Sending test Discord webhook...".to_string()));

        thread::spawn(move || {
            let res = webhook::send_webhook(&url, &WebhookEvent::Test);
            let _ = tx.send(res);
            repaint_ctx.request_repaint();
        });
    }

    fn poll_webhook_test(&mut self) {
        let Some(rx) = &self.pending_webhook_test else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(())) => {
                self.pending_webhook_test = None;
                self.feedback = Some(Feedback::Success(
                    "Test Discord webhook delivered.".to_string(),
                ));
            }
            Ok(Err(err)) => {
                self.pending_webhook_test = None;
                self.feedback = Some(Feedback::Error(err));
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.pending_webhook_test = None;
                self.feedback = Some(Feedback::Error(
                    "Webhook test worker stopped unexpectedly.".to_string(),
                ));
            }
        }
    }

    fn toggle_pin(&mut self, user_id: u64) {
        let prev = self.accounts.clone();
        if let Some(acc) = self.accounts.iter_mut().find(|a| a.user_id == user_id) {
            acc.pinned = !acc.pinned;
        } else {
            return;
        }
        self.sort_accounts_pinned_first();
        if let Err(err) = storage::save_accounts(&self.accounts) {
            self.accounts = prev;
            self.feedback = Some(Feedback::Error(err));
        }
    }

    fn toggle_streamer_mode(&mut self) {
        let mut updated = self.settings.clone();
        updated.streamer_mode = !updated.streamer_mode;
        match storage::save_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
                let msg = if self.settings.streamer_mode {
                    "Streamer mode enabled."
                } else {
                    "Streamer mode disabled."
                };
                self.feedback = Some(Feedback::Info(msg.to_string()));
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn toggle_theme(&mut self, ctx: &egui::Context) {
        let mut updated = self.settings.clone();
        updated.theme = match updated.theme {
            AppTheme::Dark => AppTheme::Light,
            AppTheme::Light => AppTheme::Dark,
        };
        match storage::save_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
                theme::apply(ctx, self.settings.theme);
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn toggle_kill_tray_roblox(&mut self) {
        let mut updated = self.settings.clone();
        updated.kill_tray_roblox = !updated.kill_tray_roblox;
        match storage::save_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
                if !self.settings.kill_tray_roblox {
                    self.hidden_roblox_pids.clear();
                }
                let msg = if self.settings.kill_tray_roblox {
                    "Auto-kill tray Roblox enabled."
                } else {
                    "Auto-kill tray Roblox disabled."
                };
                self.feedback = Some(Feedback::Info(msg.to_string()));
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn check_cooldown_remaining(&self) -> Option<Duration> {
        let last = self.last_check_at?;
        CHECK_COOLDOWN.checked_sub(last.elapsed())
    }

    fn follow_lookup_cooldown_remaining(&self) -> Option<Duration> {
        let last = self.last_follow_lookup_at?;
        FOLLOW_LOOKUP_COOLDOWN.checked_sub(last.elapsed())
    }

    fn friends_load_cooldown_remaining(&self) -> Option<Duration> {
        let last = self.last_friends_load_at?;
        FRIENDS_LOAD_COOLDOWN.checked_sub(last.elapsed())
    }

    fn active_friends_account(&self) -> Option<&AccountRecord> {
        if let Some(id) = self.friends_account_id
            && let Some(acc) = self.accounts.iter().find(|a| a.user_id == id)
        {
            return Some(acc);
        }
        self.accounts
            .iter()
            .find(|a| self.session_states.get(&a.user_id).copied() != Some(SessionState::Invalid))
            .or_else(|| self.accounts.first())
    }

    fn start_friends_load(&mut self, ctx: &egui::Context) {
        if self.pending_friends_load.is_some()
            || self.friends_load_cooldown_remaining().is_some()
        {
            return;
        }
        let Some(account) = self.active_friends_account().cloned() else {
            self.feedback = Some(Feedback::Error(
                "Add a saved account before loading friends.".to_string(),
            ));
            return;
        };

        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        let user_id = account.user_id;
        let username = account.username.clone();
        let cookie = account.cookie.clone();
        let label = self.account_status_label(user_id, &username);

        self.friends_account_id = Some(user_id);
        self.last_friends_load_at = Some(Instant::now());
        self.pending_friends_load = Some(rx);
        self.feedback = Some(Feedback::Info(format!("Loading friends for {label}...")));

        thread::spawn(move || {
            let result = friends::fetch_friends_in_game(&cookie, user_id);
            let _ = tx.send(FriendsLoadMessage {
                user_id,
                username,
                result,
            });
            repaint_ctx.request_repaint();
        });
    }

    fn poll_friends_load(&mut self) {
        let Some(rx) = &self.pending_friends_load else {
            return;
        };

        match rx.try_recv() {
            Ok(msg) => {
                self.pending_friends_load = None;
                let label = self.account_status_label(msg.user_id, &msg.username);
                match msg.result {
                    Ok(list) => {
                        let total = list.len();
                        let joinable = list.iter().filter(|f| f.is_joinable()).count();
                        self.friends_list = list;
                        self.friends_loaded_for = Some(msg.user_id);
                        self.feedback = if total == 0 {
                            Some(Feedback::Info(format!(
                                "No friends online or in game for {label}."
                            )))
                        } else {
                            Some(Feedback::Success(format!(
                                "Loaded {total} online friend{} ({joinable} joinable).",
                                if total == 1 { "" } else { "s" }
                            )))
                        };
                    }
                    Err(err) => {
                        if is_expired_cookie_error(&err) {
                            self.session_states
                                .insert(msg.user_id, SessionState::Invalid);
                            self.feedback = Some(Feedback::Error(format!(
                                "{label}: Session expired or human check required."
                            )));
                        } else {
                            self.feedback = Some(Feedback::Error(err));
                        }
                    }
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.pending_friends_load = None;
                self.feedback = Some(Feedback::Error(
                    "Friends worker stopped unexpectedly.".to_string(),
                ));
            }
        }
    }

    fn start_player_lookup(&mut self, ctx: &egui::Context) {
        if self.pending_player_lookup.is_some()
            || self.follow_lookup_cooldown_remaining().is_some()
        {
            return;
        }
        let clean_name = match friends::validate_username(&self.follow_username_input) {
            Ok(name) => name,
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
                return;
            }
        };
        let Some(account) = self.active_friends_account().cloned() else {
            self.feedback = Some(Feedback::Error(
                "Add a saved account before looking up players.".to_string(),
            ));
            return;
        };

        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        let lookup_user_id = account.user_id;
        let lookup_username = account.username.clone();
        let cookie = account.cookie.clone();
        let target_label = if self.settings.streamer_mode {
            "player".to_string()
        } else {
            clean_name.clone()
        };

        self.last_follow_lookup_at = Some(Instant::now());
        self.pending_player_lookup = Some(rx);
        self.feedback = Some(Feedback::Info(format!("Looking up {target_label}...")));

        thread::spawn(move || {
            let result = friends::lookup_player_join_target(&cookie, &clean_name);
            let _ = tx.send(PlayerLookupMessage {
                lookup_user_id,
                lookup_username,
                result,
            });
            repaint_ctx.request_repaint();
        });
    }

    fn poll_player_lookup(&mut self) {
        let Some(rx) = &self.pending_player_lookup else {
            return;
        };

        match rx.try_recv() {
            Ok(msg) => {
                self.pending_player_lookup = None;
                let acct_label =
                    self.account_status_label(msg.lookup_user_id, &msg.lookup_username);
                match msg.result {
                    Ok(PlayerLookupResult::Joinable {
                        username,
                        place_id,
                        job_id,
                        game_name,
                        ..
                    }) => {
                        self.target_input = format!(
                            "roblox://experiences/start?placeId={place_id}&gameInstanceId={job_id}"
                        );
                        let who = if self.settings.streamer_mode {
                            "Player".to_string()
                        } else {
                            username
                        };
                        let loc = game_name.unwrap_or_else(|| format!("Place {place_id}"));
                        self.feedback = Some(Feedback::Success(format!(
                            "Found {who} in {loc} — Launch Target ready."
                        )));
                    }
                    Ok(PlayerLookupResult::JoinsDisabledOrHidden {
                        username,
                        status_text,
                    }) => {
                        let who = if self.settings.streamer_mode {
                            "Player".to_string()
                        } else {
                            username
                        };
                        self.feedback = Some(Feedback::Info(format!(
                            "{who}: {status_text}."
                        )));
                    }
                    Ok(PlayerLookupResult::Offline { username }) => {
                        let who = if self.settings.streamer_mode {
                            "Player".to_string()
                        } else {
                            username
                        };
                        self.feedback = Some(Feedback::Info(format!(
                            "{who} is currently offline."
                        )));
                    }
                    Err(err) => {
                        if is_expired_cookie_error(&err) {
                            self.session_states
                                .insert(msg.lookup_user_id, SessionState::Invalid);
                            self.feedback = Some(Feedback::Error(format!(
                                "{acct_label}: Session expired or human check required."
                            )));
                        } else {
                            self.feedback = Some(Feedback::Error(err));
                        }
                    }
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.pending_player_lookup = None;
                self.feedback = Some(Feedback::Error(
                    "Player lookup worker stopped unexpectedly.".to_string(),
                ));
            }
        }
    }

    fn start_make_friends(&mut self, ctx: &egui::Context) {
        if self.pending_make_friends.is_some() {
            return;
        }

        let selected_accounts: Vec<AccountRecord> = self
            .accounts
            .iter()
            .filter(|a| self.selected_ids.contains(&a.user_id))
            .cloned()
            .collect();
        let selected_ids: Vec<u64> = selected_accounts.iter().map(|a| a.user_id).collect();
        let pairs = friends::build_friend_pairs(
            &selected_ids,
            self.friend_graph_mode,
            self.friend_star_center_id,
        );
        if pairs.is_empty() {
            self.feedback = Some(Feedback::Error(
                "Select at least 2 accounts to connect as friends.".to_string(),
            ));
            return;
        }

        let account_map: HashMap<u64, (String, String)> = selected_accounts
            .into_iter()
            .map(|a| (a.user_id, (a.username, a.cookie)))
            .collect();
        let total = pairs.len();
        let delay = Duration::from_secs(
            self.make_friends_delay_secs
                .clamp(MIN_MAKE_FRIENDS_DELAY_SECS, MAX_MAKE_FRIENDS_DELAY_SECS),
        );

        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let repaint_ctx = ctx.clone();

        self.pending_make_friends = Some(rx);
        self.make_friends_cancel_flag = Some(cancel);
        let start_msg = format!("Connecting 0/{total}...");
        self.make_friends_progress = Some(start_msg.clone());
        self.feedback = Some(Feedback::Info(start_msg));

        thread::spawn(move || {
            let mut connected = 0usize;
            let mut already = 0usize;

            for (idx, pair) in pairs.into_iter().enumerate() {
                if worker_cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(MakeFriendsEvent::Canceled {
                        done: idx,
                        total,
                    });
                    repaint_ctx.request_repaint();
                    return;
                }

                let Some((from_name, from_cookie)) = account_map.get(&pair.from_user_id) else {
                    continue;
                };
                let Some((to_name, to_cookie)) = account_map.get(&pair.to_user_id) else {
                    continue;
                };

                let step = idx + 1;
                let _ = tx.send(MakeFriendsEvent::Connecting {
                    step,
                    total,
                    from_id: pair.from_user_id,
                    from_name: from_name.clone(),
                    to_id: pair.to_user_id,
                    to_name: to_name.clone(),
                });
                repaint_ctx.request_repaint();

                match friends::connect_pair(
                    from_cookie,
                    pair.from_user_id,
                    to_cookie,
                    pair.to_user_id,
                ) {
                    Ok(FriendPairOutcome::Connected | FriendPairOutcome::RequestSentPendingAccept) => {
                        connected += 1;
                    }
                    Ok(FriendPairOutcome::AlreadyFriends) => {
                        already += 1;
                    }
                    Err(err) => {
                        let is_challenge_or_auth = is_expired_cookie_error(&err);
                        let is_rate_limit = is_rate_limit_error(&err);
                        let _ = tx.send(MakeFriendsEvent::StoppedError {
                            reason: err,
                            is_challenge_or_auth,
                            is_rate_limit,
                        });
                        repaint_ctx.request_repaint();
                        return;
                    }
                }

                let remaining_pairs = total - step;
                if remaining_pairs > 0 {
                    let wait_start = Instant::now();
                    let mut last_announced = u64::MAX;
                    while let Some(rem) = delay.checked_sub(wait_start.elapsed()) {
                        if worker_cancel.load(Ordering::Relaxed) {
                            let _ = tx.send(MakeFriendsEvent::Canceled { done: step, total });
                            repaint_ctx.request_repaint();
                            return;
                        }
                        let secs = rem.as_secs() + u64::from(rem.subsec_millis() > 0);
                        if secs != last_announced {
                            last_announced = secs;
                            let _ = tx.send(MakeFriendsEvent::Waiting {
                                secs,
                                remaining_pairs,
                                total,
                            });
                            repaint_ctx.request_repaint();
                        }
                        thread::sleep(MAKE_FRIENDS_CANCEL_TICK.min(rem));
                    }
                }
            }

            let _ = tx.send(MakeFriendsEvent::Completed {
                connected,
                already,
                total,
            });
            repaint_ctx.request_repaint();
        });
    }

    fn cancel_make_friends(&mut self) {
        if let Some(flag) = &self.make_friends_cancel_flag {
            flag.store(true, Ordering::Relaxed);
            self.make_friends_progress = Some("Canceling...".to_string());
            self.feedback = Some(Feedback::Info("Canceling Make Friends...".to_string()));
        }
    }

    fn poll_make_friends(&mut self) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.pending_make_friends {
            loop {
                match rx.try_recv() {
                    Ok(ev) => events.push(ev),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        let mut finished = false;
        for event in events {
            match event {
                MakeFriendsEvent::Connecting {
                    step,
                    total,
                    from_id,
                    from_name,
                    to_id,
                    to_name,
                } => {
                    let from_label = self.account_status_label(from_id, &from_name);
                    let to_label = self.account_status_label(to_id, &to_name);
                    let msg = format!("Connecting {step}/{total} ({from_label} ↔ {to_label})...");
                    self.make_friends_progress = Some(msg.clone());
                    self.feedback = Some(Feedback::Info(msg));
                }
                MakeFriendsEvent::Waiting {
                    secs,
                    remaining_pairs,
                    total,
                } => {
                    let msg = format!(
                        "Waiting {secs}s before next pair... ({remaining_pairs}/{total} left)"
                    );
                    self.make_friends_progress = Some(msg.clone());
                    self.feedback = Some(Feedback::Info(msg));
                }
                MakeFriendsEvent::StoppedError {
                    reason,
                    is_challenge_or_auth,
                    is_rate_limit,
                } => {
                    finished = true;
                    let msg = if is_rate_limit {
                        "Paused/stopped: Rate limited (HTTP 429).".to_string()
                    } else if is_challenge_or_auth {
                        "Stopped: Session expired or human check required.".to_string()
                    } else {
                        format!("Make Friends stopped: {reason}")
                    };
                    self.feedback = Some(Feedback::Error(msg));
                }
                MakeFriendsEvent::Completed {
                    connected,
                    already,
                    total,
                } => {
                    finished = true;
                    let msg = if already > 0 {
                        format!(
                            "Make Friends complete ({total}/{total}: {connected} connected, {already} already friends)."
                        )
                    } else {
                        format!("Make Friends complete ({connected}/{total} connected).")
                    };
                    self.feedback = Some(Feedback::Success(msg));
                }
                MakeFriendsEvent::Canceled { done, total } => {
                    finished = true;
                    self.feedback = Some(Feedback::Info(format!(
                        "Make Friends canceled ({done}/{total} processed)."
                    )));
                }
            }
        }

        if disconnected && !finished {
            finished = true;
            self.feedback = Some(Feedback::Error(
                "Make Friends worker stopped unexpectedly.".to_string(),
            ));
        }

        if finished {
            self.pending_make_friends = None;
            self.make_friends_cancel_flag = None;
            self.make_friends_progress = None;
        }
    }

    fn start_session_check(&mut self, ctx: &egui::Context) {
        if self.pending_session_check.is_some()
            || self.accounts.is_empty()
            || self.check_cooldown_remaining().is_some()
        {
            return;
        }

        let snapshot: Vec<(u64, String)> = self
            .accounts
            .iter()
            .map(|a| (a.user_id, a.cookie.clone()))
            .collect();
        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();

        self.pending_session_check = Some(rx);
        self.feedback = Some(Feedback::Info(format!(
            "Checking {} account{}...",
            snapshot.len(),
            if snapshot.len() == 1 { "" } else { "s" }
        )));

        thread::spawn(move || {
            let mut valid = 0usize;
            let mut invalid = 0usize;
            let mut unknown = 0usize;
            let mut issues = 0usize;
            let mut stopped_early: Option<String> = None;

            for (idx, (user_id, cookie)) in snapshot.into_iter().enumerate() {
                if idx > 0 {
                    thread::sleep(CHECK_ACCOUNT_PAUSE);
                }

                let _ = tx.send(SessionCheckEvent::Checking(user_id));
                repaint_ctx.request_repaint();

                match roblox::validate_cookie(&cookie) {
                    Ok(_) => {
                        match roblox::check_moderation(&cookie) {
                            Ok(ModerationStatus::CheckRequired) => {
                                invalid += 1;
                                let _ = tx.send(SessionCheckEvent::Result {
                                    user_id,
                                    state: SessionState::Invalid,
                                    moderation: Some(ModerationStatus::CheckRequired),
                                });
                                repaint_ctx.request_repaint();
                                stopped_early = Some(
                                    "Human check required — account check stopped early."
                                        .to_string(),
                                );
                                break;
                            }
                            Ok(mod_status) => {
                                valid += 1;
                                if matches!(
                                    mod_status,
                                    ModerationStatus::Warning { .. }
                                        | ModerationStatus::Banned { .. }
                                        | ModerationStatus::TermsPending
                                ) {
                                    issues += 1;
                                }
                                let _ = tx.send(SessionCheckEvent::Result {
                                    user_id,
                                    state: SessionState::Valid,
                                    moderation: Some(mod_status),
                                });
                                repaint_ctx.request_repaint();
                            }
                            Err(err) if is_rate_limit_error(&err) => {
                                valid += 1;
                                let _ = tx.send(SessionCheckEvent::Result {
                                    user_id,
                                    state: SessionState::Valid,
                                    moderation: None,
                                });
                                repaint_ctx.request_repaint();
                                stopped_early = Some(
                                    "Rate limited (HTTP 429) — account check stopped early."
                                        .to_string(),
                                );
                                break;
                            }
                            Err(_) => {
                                valid += 1;
                                let _ = tx.send(SessionCheckEvent::Result {
                                    user_id,
                                    state: SessionState::Valid,
                                    moderation: Some(ModerationStatus::Unknown),
                                });
                                repaint_ctx.request_repaint();
                            }
                        }
                    }
                    Err(err) if is_expired_cookie_error(&err) => {
                        invalid += 1;
                        let is_challenge = err == roblox::CHALLENGE_ERROR_MSG
                            || err.contains("Human check")
                            || err.contains("Account locked");
                        let _ = tx.send(SessionCheckEvent::Result {
                            user_id,
                            state: SessionState::Invalid,
                            moderation: if is_challenge {
                                Some(ModerationStatus::CheckRequired)
                            } else {
                                None
                            },
                        });
                        repaint_ctx.request_repaint();
                        if is_challenge {
                            stopped_early = Some(
                                "Human check required — account check stopped early.".to_string(),
                            );
                            break;
                        }
                    }
                    Err(err) if is_rate_limit_error(&err) => {
                        unknown += 1;
                        let _ = tx.send(SessionCheckEvent::Result {
                            user_id,
                            state: SessionState::Unknown,
                            moderation: None,
                        });
                        repaint_ctx.request_repaint();
                        stopped_early = Some(
                            "Rate limited (HTTP 429) — account check stopped early.".to_string(),
                        );
                        break;
                    }
                    Err(_) => {
                        unknown += 1;
                        let _ = tx.send(SessionCheckEvent::Result {
                            user_id,
                            state: SessionState::Unknown,
                            moderation: None,
                        });
                        repaint_ctx.request_repaint();
                    }
                }
            }

            let _ = tx.send(SessionCheckEvent::Done {
                valid,
                invalid,
                unknown,
                issues,
                stopped_early,
            });
            repaint_ctx.request_repaint();
        });
    }

    fn poll_session_check(&mut self) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.pending_session_check {
            loop {
                match rx.try_recv() {
                    Ok(ev) => events.push(ev),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        let mut finished = false;
        for event in events {
            match event {
                SessionCheckEvent::Checking(user_id) => {
                    self.session_states.insert(user_id, SessionState::Checking);
                }
                SessionCheckEvent::Result {
                    user_id,
                    state,
                    moderation,
                } => {
                    self.session_states.insert(user_id, state);
                    if let Some(mod_status) = &moderation {
                        self.moderation.insert(user_id, mod_status.clone());
                    } else if state != SessionState::Valid {
                        self.moderation.remove(&user_id);
                    }

                    let acct_label = self.account_label_by_id(user_id);
                    if state == SessionState::Invalid {
                        let reason = match moderation {
                            Some(ModerationStatus::CheckRequired) => {
                                "Human check / verification required.".to_string()
                            }
                            _ => "Session expired or human check required.".to_string(),
                        };
                        self.dispatch_webhook(WebhookEvent::SessionInvalid {
                            account_label: acct_label,
                            reason,
                        });
                    } else if let Some(mod_status) = moderation {
                        match mod_status {
                            ModerationStatus::Warning { reason } => {
                                let detail = reason
                                    .map(|r| format!("Moderation warning: {r}"))
                                    .unwrap_or_else(|| "Active Roblox warning detected.".to_string());
                                self.dispatch_webhook(WebhookEvent::SessionInvalid {
                                    account_label: acct_label,
                                    reason: detail,
                                });
                            }
                            ModerationStatus::Banned { reason } => {
                                let detail = reason
                                    .map(|r| format!("Account banned: {r}"))
                                    .unwrap_or_else(|| "Account banned or suspended.".to_string());
                                self.dispatch_webhook(WebhookEvent::SessionInvalid {
                                    account_label: acct_label,
                                    reason: detail,
                                });
                            }
                            _ => {}
                        }
                    }
                }
                SessionCheckEvent::Done {
                    valid,
                    invalid,
                    unknown,
                    issues,
                    stopped_early,
                } => {
                    finished = true;
                    self.last_check_at = Some(Instant::now());
                    self.feedback = if let Some(reason) = stopped_early {
                        Some(Feedback::Error(reason))
                    } else if invalid > 0 {
                        Some(Feedback::Error(format!(
                            "Session expired or human check required ({invalid} invalid, {valid} valid)."
                        )))
                    } else if issues > 0 {
                        Some(Feedback::Error(format!(
                            "Account check: {valid} valid, {issues} moderation notice{}.",
                            if issues == 1 { "" } else { "s" }
                        )))
                    } else if unknown > 0 {
                        Some(Feedback::Info(format!(
                            "Account check: {valid} valid, {unknown} unreachable."
                        )))
                    } else {
                        Some(Feedback::Success(format!(
                            "All {valid} account{} healthy (All good).",
                            if valid == 1 { "" } else { "s" }
                        )))
                    };
                }
            }
        }

        if disconnected && !finished {
            finished = true;
            self.last_check_at = Some(Instant::now());
            self.feedback = Some(Feedback::Error(
                "Session check worker stopped unexpectedly.".to_string(),
            ));
        }

        if finished {
            self.pending_session_check = None;
        }
    }

    fn refresh_client_state(&mut self) {
        self.installed_versions = downloader::list_installed_versions();
        self.resolved_client = roblox::resolve_roblox_client(
            &self.settings.selected_client,
            self.settings.custom_roblox_exe.as_deref(),
        );
    }

    fn select_client(&mut self, selection: ClientSelection) {
        if selection == self.settings.selected_client {
            return;
        }
        let mut updated = self.settings.clone();
        updated.selected_client = selection;
        match storage::save_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
                self.refresh_client_state();
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn save_custom_client_path(&mut self) {
        let cleaned = self
            .custom_exe_input
            .trim()
            .trim_matches('"')
            .trim()
            .to_string();

        if cleaned.is_empty() {
            self.clear_custom_client_path();
            return;
        }

        match roblox::resolve_roblox_client(&ClientSelection::Custom, Some(&cleaned)) {
            Ok(resolved) => {
                let mut updated = self.settings.clone();
                updated.custom_roblox_exe = Some(cleaned.clone());
                updated.selected_client = ClientSelection::Custom;
                match storage::save_settings(&updated) {
                    Ok(()) => {
                        self.settings = updated;
                        self.custom_exe_input = cleaned;
                        self.resolved_client = Ok(resolved);
                        self.feedback = Some(Feedback::Success(
                            "Saved custom Roblox client path.".to_string(),
                        ));
                    }
                    Err(err) => {
                        self.feedback = Some(Feedback::Error(err));
                    }
                }
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn update_server_find_mode(
        &mut self,
        mode: ServerFindMode,
        direct_place_id: Option<u64>,
        group_size: usize,
    ) {
        if mode == self.settings.server_find_mode {
            return;
        }
        let mut updated = self.settings.clone();
        updated.server_find_mode = mode;
        match storage::save_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
                if let Some(pid) = direct_place_id {
                    let _ = self.apply_cached_servers(pid, group_size, mode);
                }
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn has_fresh_server_cache(&self, place_id: u64) -> bool {
        self.server_cache
            .as_ref()
            .is_some_and(|c| c.place_id == place_id && c.fetched_at.elapsed() < SERVER_CACHE_TTL)
    }

    fn apply_cached_servers(
        &mut self,
        place_id: u64,
        group_size: usize,
        mode: ServerFindMode,
    ) -> bool {
        let Some(cache) = &self.server_cache else {
            return false;
        };
        if cache.place_id != place_id || cache.fetched_at.elapsed() >= SERVER_CACHE_TTL {
            return false;
        }
        let matches = select_top_servers(&cache.servers, group_size, mode);
        self.apply_server_matches(place_id, group_size, matches, true);
        true
    }

    fn apply_server_matches(
        &mut self,
        place_id: u64,
        group_size: usize,
        matches: Vec<PublicServer>,
        from_cache: bool,
    ) {
        if let Some(best) = matches.first() {
            self.target_input = format!(
                "roblox://experiences/start?placeId={place_id}&gameInstanceId={}",
                best.id
            );
            let ping_part = best.ping.map(|p| format!(", {p}ms")).unwrap_or_default();
            let src = if from_cache { " (cached)" } else { "" };
            self.feedback = Some(Feedback::Success(format!(
                "Found {} matching server{}{} — selected {}/{}{ping_part}.",
                matches.len(),
                if matches.len() == 1 { "" } else { "s" },
                src,
                best.playing,
                best.max_players
            )));
            self.server_results_place_id = Some(place_id);
            self.server_results = matches;
        } else {
            self.server_results.clear();
            self.server_results_place_id = None;
            self.feedback = Some(Feedback::Info(format!(
                "No public server found with {group_size}+ open slots."
            )));
        }
    }

    fn start_server_find(
        &mut self,
        ctx: &egui::Context,
        place_id: u64,
        group_size: usize,
        force_refetch: bool,
    ) {
        if self.pending_server_find.is_some() {
            return;
        }
        let mode = self.settings.server_find_mode;
        if !force_refetch && self.apply_cached_servers(place_id, group_size, mode) {
            return;
        }

        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();

        self.pending_server_find = Some(rx);
        self.feedback = Some(Feedback::Info(format!(
            "Searching public servers ({}, group {group_size})...",
            mode.label()
        )));

        thread::spawn(move || {
            let result = servers::fetch_public_servers(place_id, 3);
            let _ = tx.send(ServerFindMessage {
                place_id,
                group_size,
                mode,
                result,
            });
            repaint_ctx.request_repaint();
        });
    }

    fn poll_server_find(&mut self) {
        let Some(rx) = &self.pending_server_find else {
            return;
        };

        match rx.try_recv() {
            Ok(msg) => {
                self.pending_server_find = None;
                match msg.result {
                    Ok(all_servers) => {
                        let matches =
                            select_top_servers(&all_servers, msg.group_size, msg.mode);
                        self.server_cache = Some(ServerListCache {
                            place_id: msg.place_id,
                            servers: all_servers,
                            fetched_at: Instant::now(),
                        });
                        self.apply_server_matches(msg.place_id, msg.group_size, matches, false);
                    }
                    Err(err) => {
                        self.feedback = Some(Feedback::Error(err));
                    }
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.pending_server_find = None;
                self.feedback = Some(Feedback::Error(
                    "Server finder worker stopped unexpectedly.".to_string(),
                ));
            }
        }
    }

    fn start_game_metadata_fetch(&mut self, ctx: &egui::Context) {
        if self.pending_game_meta.is_some() {
            return;
        }
        let need_names = self.favorites.place_ids_needing_names();
        let need_icons: Vec<u64> = self
            .favorites
            .all_place_ids()
            .into_iter()
            .filter(|id| !self.game_icons.contains_key(id))
            .collect();

        if need_names.is_empty() && need_icons.is_empty() {
            return;
        }

        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        self.pending_game_meta = Some(rx);

        thread::spawn(move || {
            let mut names = HashMap::new();
            for pid in need_names {
                if let Ok(title) = favorites::fetch_game_name(pid) {
                    names.insert(pid, title);
                }
            }

            let mut icons = HashMap::new();
            if let Ok(pngs) = favorites::fetch_game_icon_pngs(&need_icons) {
                for (pid, bytes) in pngs {
                    if let Ok(img) =
                        image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
                    {
                        let rgba = img.to_rgba8();
                        let resized = image::imageops::resize(
                            &rgba,
                            80,
                            80,
                            image::imageops::FilterType::Lanczos3,
                        );
                        let (w, h) = resized.dimensions();
                        icons.insert(
                            pid,
                            DecodedAvatar {
                                width: w as usize,
                                height: h as usize,
                                rgba: resized.into_raw(),
                            },
                        );
                    }
                }
            }

            let _ = tx.send(GameMetaResult { names, icons });
            repaint_ctx.request_repaint();
        });
    }

    fn poll_game_metadata(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.pending_game_meta else {
            return;
        };

        match rx.try_recv() {
            Ok(result) => {
                self.pending_game_meta = None;
                let mut changed = false;
                for (pid, name) in result.names {
                    if self.favorites.update_game_name(pid, &name) {
                        changed = true;
                    }
                }
                if changed {
                    let _ = favorites::save_favorites(&self.favorites);
                }
                for (pid, icon) in result.icons {
                    let color_image = ColorImage::from_rgba_unmultiplied(
                        [icon.width, icon.height],
                        &icon.rgba,
                    );
                    let handle = ctx.load_texture(
                        format!("game_icon_{pid}"),
                        color_image,
                        TextureOptions::LINEAR,
                    );
                    self.game_icons.insert(pid, handle);
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.pending_game_meta = None;
            }
        }
    }

    fn add_favorite_game(&mut self, ctx: &egui::Context, place_id: u64, vip_link: Option<VipLink>) {
        let mut updated = self.favorites.clone();
        let existing_name = updated.known_game_name(place_id).map(str::to_string);
        updated.upsert_favorite(place_id, existing_name, vip_link);
        match favorites::save_favorites(&updated) {
            Ok(()) => {
                self.favorites = updated;
                self.show_save_vip_drawer = false;
                self.fav_vip_label_input.clear();
                self.show_favorites_drawer = true;
                self.favorites_tab = FavoritesTab::Favorites;
                self.feedback = Some(Feedback::Success(format!(
                    "Saved favorite for Place {place_id}."
                )));
                self.start_game_metadata_fetch(ctx);
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn remove_favorite_game(&mut self, place_id: u64) {
        let mut updated = self.favorites.clone();
        if !updated.remove_favorite(place_id) {
            return;
        }
        match favorites::save_favorites(&updated) {
            Ok(()) => {
                self.favorites = updated;
                if self.adding_vip_for_place == Some(place_id) {
                    self.adding_vip_for_place = None;
                }
                self.feedback = Some(Feedback::Info("Removed favorite game.".to_string()));
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn add_vip_to_favorite(&mut self, place_id: u64, label: String, target: String) {
        if let Err(err) = roblox::parse_target(&target) {
            self.feedback = Some(Feedback::Error(err));
            return;
        }
        let mut updated = self.favorites.clone();
        if let Err(err) = updated.add_vip_link(place_id, label.clone(), target) {
            self.feedback = Some(Feedback::Error(err));
            return;
        }
        match favorites::save_favorites(&updated) {
            Ok(()) => {
                self.favorites = updated;
                self.adding_vip_for_place = None;
                self.fav_vip_label_input.clear();
                self.fav_vip_target_input.clear();
                self.feedback = Some(Feedback::Success(format!(
                    "Saved VIP link: {}",
                    label.trim()
                )));
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn remove_vip_from_favorite(&mut self, place_id: u64, idx: usize) {
        let mut updated = self.favorites.clone();
        if !updated.remove_vip_link(place_id, idx) {
            return;
        }
        match favorites::save_favorites(&updated) {
            Ok(()) => {
                self.favorites = updated;
                self.feedback = Some(Feedback::Info("Removed VIP link.".to_string()));
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn record_recent_launch(&mut self, ctx: &egui::Context, target: &LaunchTarget) {
        let canonical = canonical_target_string(target);
        let job_short = target
            .game_instance_id
            .as_deref()
            .map(|id| id.chars().take(8).collect::<String>());
        let name = self
            .favorites
            .known_game_name(target.place_id)
            .map(str::to_string)
            .unwrap_or_else(|| format!("Place {}", target.place_id));

        self.favorites
            .record_recent(target.place_id, name, canonical, job_short);
        let _ = favorites::save_favorites(&self.favorites);
        self.start_game_metadata_fetch(ctx);
    }

    fn update_resource_limits(&mut self, limits: ResourceLimits) {
        let normalized = limits.normalized();
        if normalized == self.settings.resource_limits {
            return;
        }
        let mut updated = self.settings.clone();
        updated.resource_limits = normalized;
        match storage::save_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn toggle_pre_launch_isolation(&mut self) {
        let mut updated = self.settings.clone();
        updated.pre_launch_isolation = !updated.pre_launch_isolation;
        match storage::save_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
                let msg = if self.settings.pre_launch_isolation {
                    "Pre-launch isolation enabled."
                } else {
                    "Pre-launch isolation disabled."
                };
                self.feedback = Some(Feedback::Info(msg.to_string()));
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn start_manual_cleanup(&mut self, ctx: &egui::Context) {
        if self.pending_cleanup.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        self.pending_cleanup = Some(rx);
        self.feedback = Some(Feedback::Info(
            "Checking Roblox processes for cleanup...".to_string(),
        ));

        thread::spawn(move || {
            let result = isolation::clean_if_idle();
            let _ = tx.send(result);
            repaint_ctx.request_repaint();
        });
    }

    fn poll_manual_cleanup(&mut self) {
        let Some(rx) = &self.pending_cleanup else {
            return;
        };

        match rx.try_recv() {
            Ok(Ok(CleanupOutcome::Cleaned {
                files_removed,
                dirs_removed,
            })) => {
                self.pending_cleanup = None;
                if files_removed == 0 && dirs_removed == 0 {
                    self.feedback = Some(Feedback::Info(
                        "Local Roblox cache is already clean.".to_string(),
                    ));
                } else {
                    self.feedback = Some(Feedback::Success(format!(
                        "Cleaned {files_removed} file{}, {dirs_removed} folder{}.",
                        if files_removed == 1 { "" } else { "s" },
                        if dirs_removed == 1 { "" } else { "s" },
                    )));
                }
            }
            Ok(Ok(CleanupOutcome::SkippedRobloxRunning { running_count })) => {
                self.pending_cleanup = None;
                self.feedback = Some(Feedback::Info(format!(
                    "Skipped cleanup: {running_count} Roblox client{} running.",
                    if running_count == 1 { "" } else { "s" }
                )));
            }
            Ok(Err(err)) => {
                self.pending_cleanup = None;
                self.feedback = Some(Feedback::Error(err));
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.pending_cleanup = None;
                self.feedback = Some(Feedback::Error(
                    "Cleanup worker stopped unexpectedly.".to_string(),
                ));
            }
        }
    }

    fn clear_custom_client_path(&mut self) {
        let mut updated = self.settings.clone();
        updated.custom_roblox_exe = None;
        if updated.selected_client == ClientSelection::Custom {
            updated.selected_client = ClientSelection::Auto;
        }
        match storage::save_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
                self.custom_exe_input.clear();
                self.refresh_client_state();
                self.feedback = Some(Feedback::Info(
                    "Cleared custom Roblox client path.".to_string(),
                ));
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn start_portable_download(&mut self, ctx: &egui::Context) {
        if self.pending_download.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let repaint_ctx = ctx.clone();

        self.pending_download = Some(rx);
        self.download_cancel_flag = Some(cancel);
        self.download_progress = Some(("Starting portable download...".to_string(), 0.01));
        self.feedback = Some(Feedback::Info(
            "Installing latest portable Roblox build...".to_string(),
        ));

        thread::spawn(move || {
            downloader::install_latest_portable(worker_cancel, tx, move || {
                repaint_ctx.request_repaint();
            });
        });
    }

    fn cancel_portable_download(&mut self) {
        if let Some(flag) = &self.download_cancel_flag {
            flag.store(true, Ordering::Relaxed);
            self.feedback = Some(Feedback::Info("Canceling portable download...".to_string()));
        }
    }

    fn poll_portable_download(&mut self) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.pending_download {
            loop {
                match rx.try_recv() {
                    Ok(ev) => events.push(ev),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        let mut finished = false;
        for event in events {
            match event {
                DownloadEvent::Progress { text, fraction } => {
                    self.download_progress = Some((text.clone(), fraction));
                    self.feedback = Some(Feedback::Info(text));
                }
                DownloadEvent::Completed {
                    version,
                    already_installed,
                } => {
                    finished = true;
                    let mut updated = self.settings.clone();
                    updated.selected_client = ClientSelection::Portable(version.clone());
                    if storage::save_settings(&updated).is_ok() {
                        self.settings = updated;
                    }
                    self.refresh_client_state();
                    self.feedback = Some(Feedback::Success(if already_installed {
                        format!("Portable build {version} is already installed.")
                    } else {
                        format!("Installed portable build {version}.")
                    }));
                }
                DownloadEvent::Canceled => {
                    finished = true;
                    self.feedback = Some(Feedback::Info("Portable download canceled.".to_string()));
                }
                DownloadEvent::Failed(err) => {
                    finished = true;
                    self.feedback = Some(Feedback::Error(err));
                }
            }
        }

        if disconnected && !finished {
            finished = true;
            self.feedback = Some(Feedback::Error(
                "Portable download worker stopped unexpectedly.".to_string(),
            ));
        }

        if finished {
            self.pending_download = None;
            self.download_cancel_flag = None;
            self.download_progress = None;
        }
    }

    fn delete_portable_build(&mut self, version: &str) {
        match downloader::delete_installed_version(version) {
            Ok(()) => {
                if self.settings.selected_client == ClientSelection::Portable(version.to_string()) {
                    let mut updated = self.settings.clone();
                    updated.selected_client = ClientSelection::Auto;
                    if storage::save_settings(&updated).is_ok() {
                        self.settings = updated;
                    }
                }
                self.refresh_client_state();
                self.feedback = Some(Feedback::Info(format!("Deleted portable build {version}.")));
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn update_bulk_delay_secs(&mut self, new_secs: u64) {
        let clamped = storage::clamp_bulk_delay_secs(new_secs);
        if clamped == self.settings.bulk_delay_secs {
            return;
        }
        let mut updated = self.settings.clone();
        updated.bulk_delay_secs = clamped;
        match storage::save_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn update_rejoin_mode(&mut self, mode: RejoinMode) {
        if self.active_rejoin.is_some() || mode == self.settings.rejoin_mode {
            return;
        }
        let mut updated = self.settings.clone();
        updated.rejoin_mode = mode;
        match storage::save_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn update_rejoin_interval_mins(&mut self, new_mins: u64) {
        if self.active_rejoin.is_some() {
            return;
        }
        let clamped = storage::clamp_rejoin_interval_mins(new_mins);
        if clamped == self.settings.rejoin_interval_mins {
            return;
        }
        let mut updated = self.settings.clone();
        updated.rejoin_interval_mins = clamped;
        match storage::save_settings(&updated) {
            Ok(()) => {
                self.settings = updated;
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn sync_resolved_target_cache(&mut self) {
        let current = self.target_input.trim();
        if let Some((cached_input, _)) = &self.resolved_target_cache
            && cached_input != current
        {
            self.resolved_target_cache = None;
        }
    }

    fn cached_target_for(&self, raw_input: &str) -> Option<LaunchTarget> {
        let trimmed = raw_input.trim();
        self.resolved_target_cache
            .as_ref()
            .filter(|(cached_input, _)| cached_input == trimmed)
            .map(|(_, target)| target.clone())
    }

    fn cache_resolved_target(&mut self, raw_input: &str, target: LaunchTarget) {
        let trimmed = raw_input.trim();
        if !trimmed.is_empty() && self.target_input.trim() == trimmed {
            self.resolved_target_cache = Some((trimmed.to_string(), target));
        }
    }

    fn run_kill_tray_now(&mut self) {
        match window_mgr::kill_background_tray_roblox() {
            Ok(0) => {
                self.feedback = Some(Feedback::Info(
                    "No hidden tray Roblox processes found.".to_string(),
                ));
            }
            Ok(1) => {
                self.feedback = Some(Feedback::Success(
                    "Closed 1 hidden tray Roblox process.".to_string(),
                ));
            }
            Ok(n) => {
                self.feedback = Some(Feedback::Success(format!(
                    "Closed {n} hidden tray Roblox processes."
                )));
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn start_auto_rejoin(&mut self, ctx: &egui::Context) {
        if self.active_rejoin.is_some()
            || self.auto_rejoin_resolving
            || self.pending_bulk_launch.is_some()
            || self.pending_launch.is_some()
        {
            return;
        }

        self.sync_resolved_target_cache();
        let raw_input = self.target_input.trim().to_string();
        let parsed_target = if let Some(cached) = self.cached_target_for(&raw_input) {
            ParsedTarget::Direct(cached)
        } else {
            match roblox::parse_target(&raw_input) {
                Ok(t) => t,
                Err(err) => {
                    self.feedback = Some(Feedback::Error(err));
                    return;
                }
            }
        };

        let now = Instant::now();
        let monitored: Vec<MonitoredAccount> = self
            .accounts
            .iter()
            .filter(|a| self.selected_ids.contains(&a.user_id))
            .map(|a| MonitoredAccount {
                user_id: a.user_id,
                username: a.username.clone(),
                cookie: a.cookie.clone(),
                browser_tracker_id: a.browser_tracker_id.clone(),
                offline_streak: 0,
                grace_until: now + REJOIN_GRACE_PERIOD,
                last_rejoin_at: None,
            })
            .collect();

        if monitored.is_empty() {
            self.feedback = Some(Feedback::Error(
                "Select at least 1 account to monitor.".to_string(),
            ));
            return;
        }

        let count = monitored.len();
        let mode = self.settings.rejoin_mode;
        let interval_mins = storage::clamp_rejoin_interval_mins(self.settings.rejoin_interval_mins);
        let stagger = Duration::from_secs(storage::clamp_bulk_delay_secs(
            self.settings.bulk_delay_secs,
        ));
        let client_selection = self.settings.selected_client.clone();
        let custom_exe = self.settings.custom_roblox_exe.clone();
        let resource_limits = self.settings.resource_limits.clone();
        let shared_sessions = Arc::clone(&self.active_sessions);
        let needs_share_resolve = matches!(parsed_target, ParsedTarget::ShareLink { .. });

        let (tx, rx) = mpsc::channel();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop_flag);
        let repaint_ctx = ctx.clone();

        let next_timer_secs = match mode {
            RejoinMode::Timer => Some(interval_mins * 60),
            RejoinMode::OnDisconnect => None,
        };

        self.auto_rejoin_resolving = needs_share_resolve;
        self.active_rejoin = Some(ActiveRejoin {
            rx,
            stop_flag,
            mode,
            monitored_count: count,
            rejoin_count: 0,
            next_timer_secs,
        });

        let mode_label = match mode {
            RejoinMode::OnDisconnect => "On Disconnect".to_string(),
            RejoinMode::Timer => format!("Timer ({interval_mins}m)"),
        };
        if needs_share_resolve {
            self.feedback = Some(Feedback::Info(
                "Auto Rejoin: resolving share link...".to_string(),
            ));
        } else {
            self.feedback = Some(Feedback::Success(format!(
                "Auto Rejoin started ({count} account{}, {mode_label}).",
                if count == 1 { "" } else { "s" }
            )));
        }

        thread::spawn(move || {
            run_rejoin_worker(
                monitored,
                raw_input,
                parsed_target,
                client_selection,
                custom_exe,
                resource_limits,
                stagger,
                mode,
                interval_mins,
                shared_sessions,
                worker_stop,
                tx,
                repaint_ctx,
            );
        });
    }

    fn stop_auto_rejoin(&mut self) {
        self.auto_rejoin_resolving = false;
        if let Some(active) = &self.active_rejoin {
            active.stop_flag.store(true, Ordering::Relaxed);
            self.feedback = Some(Feedback::Info("Stopping Auto Rejoin...".to_string()));
        }
    }

    fn poll_auto_rejoin(&mut self) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(active) = &self.active_rejoin {
            loop {
                match active.rx.try_recv() {
                    Ok(ev) => events.push(ev),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        let mut stopped = false;
        for event in events {
            match event {
                RejoinEvent::ResolvingShareLink => {
                    self.auto_rejoin_resolving = true;
                    self.feedback = Some(Feedback::Info(
                        "Auto Rejoin: resolving share link...".to_string(),
                    ));
                }
                RejoinEvent::ShareLinkResolved { raw_input, result } => {
                    self.auto_rejoin_resolving = false;
                    match result {
                        Ok(target) => {
                            let place_id = target.place_id;
                            self.cache_resolved_target(&raw_input, target);
                            if let Some(active) = &self.active_rejoin {
                                let count = active.monitored_count;
                                let mode_label = match active.mode {
                                    RejoinMode::OnDisconnect => "On Disconnect",
                                    RejoinMode::Timer => "Timer",
                                };
                                self.feedback = Some(Feedback::Success(format!(
                                    "Auto Rejoin active ({count} account{}, {mode_label} · Place {place_id}).",
                                    if count == 1 { "" } else { "s" }
                                )));
                            }
                        }
                        Err(err) => {
                            self.feedback =
                                Some(Feedback::Error(format!("Auto Rejoin: {err}")));
                        }
                    }
                }
                RejoinEvent::PresenceUpdate(map) => {
                    self.last_presence_refresh = Some(Instant::now());
                    self.presence.extend(map);
                }
                RejoinEvent::SessionReplaced(rec) => {
                    self.record_history_entry(rec);
                }
                RejoinEvent::SessionExited(rec) => {
                    self.handle_completed_session(rec, false);
                }
                RejoinEvent::Relaunching { user_id, username } => {
                    self.launching_user_id = Some(user_id);
                    let label = self.account_status_label(user_id, &username);
                    self.feedback = Some(Feedback::Info(format!(
                        "Auto Rejoin: relaunching {label}..."
                    )));
                }
                RejoinEvent::Relaunched {
                    user_id,
                    username,
                    place_id,
                } => {
                    self.launching_user_id = None;
                    self.session_states.insert(user_id, SessionState::Valid);
                    if let Some(active) = &mut self.active_rejoin {
                        active.rejoin_count = active.rejoin_count.saturating_add(1);
                    }
                    let mode_label = match self.active_rejoin.as_ref().map(|a| a.mode) {
                        Some(RejoinMode::Timer) => "Timer",
                        _ => "On Disconnect",
                    };
                    let label = self.account_status_label(user_id, &username);
                    self.dispatch_webhook(WebhookEvent::AutoRejoinExecuted {
                        account_label: label.clone(),
                        place_id,
                        mode_label: mode_label.to_string(),
                    });
                    self.feedback = Some(Feedback::Success(format!(
                        "Auto Rejoin: relaunched {label}."
                    )));
                }
                RejoinEvent::NextTimerTick { remaining_secs } => {
                    if let Some(active) = &mut self.active_rejoin {
                        active.next_timer_secs = Some(remaining_secs);
                    }
                }
                RejoinEvent::AccountInvalid { user_id, username } => {
                    self.launching_user_id = None;
                    self.mark_account_invalid(
                        user_id,
                        &username,
                        "Session expired or human check required (removed from Auto Rejoin).",
                    );
                    if let Some(active) = &mut self.active_rejoin {
                        active.monitored_count = active.monitored_count.saturating_sub(1);
                    }
                    let label = self.account_status_label(user_id, &username);
                    self.feedback = Some(Feedback::Error(format!(
                        "Auto Rejoin ({label}): Session expired or human check required (removed from monitor)."
                    )));
                }
                RejoinEvent::AccountError {
                    user_id,
                    username,
                    place_id,
                    error,
                } => {
                    self.launching_user_id = None;
                    self.record_launch_failure(user_id, username.clone(), place_id, &error);
                    let label = self.account_status_label(user_id, &username);
                    self.feedback = Some(Feedback::Error(format!(
                        "Auto Rejoin ({label}): {error}"
                    )));
                }
                RejoinEvent::Stopped { reason, error } => {
                    stopped = true;
                    self.auto_rejoin_resolving = false;
                    if let Some(msg) = reason {
                        self.feedback = if error {
                            Some(Feedback::Error(msg))
                        } else {
                            Some(Feedback::Info(msg))
                        };
                    } else {
                        self.feedback = Some(Feedback::Info("Auto Rejoin stopped.".to_string()));
                    }
                }
            }
        }

        if disconnected && !stopped {
            stopped = true;
            self.auto_rejoin_resolving = false;
            self.feedback = Some(Feedback::Info("Auto Rejoin stopped.".to_string()));
        }

        if stopped {
            self.active_rejoin = None;
            self.auto_rejoin_resolving = false;
            self.launching_user_id = None;
        }
    }

    fn track_active_session(
        &mut self,
        account_id: u64,
        username: String,
        place_id: u64,
        child: std::process::Child,
    ) {
        let started_ms = window_mgr::process_created_ms(child.id());
        if let Ok(mut state) = self.active_sessions.lock() {
            state.recently_exited.remove(&account_id);
            state.sessions.push(ActiveSession {
                account_id,
                username,
                place_id,
                started_at: history::unix_secs_now(),
                started_ms,
                started_instant: Instant::now(),
                child,
                seen_visible_window: false,
                hidden_since: None,
                log_path: None,
            });
        }
    }

    fn handle_completed_session(&mut self, rec: SessionRecord, closed_from_tray: bool) {
        let is_drop = rec.outcome == SessionOutcome::UnexpectedDrop;
        let account_id = rec.account_id;
        let username = rec.username.clone();
        let place_id = rec.place_id;
        let exit_code = rec.exit_code;
        let duration_secs = rec.duration_secs;
        self.record_history_entry(rec);

        if closed_from_tray {
            let label = self.account_status_label(account_id, &username);
            self.feedback = Some(Feedback::Info(format!(
                "Closed tray Roblox process for {label}."
            )));
        } else if is_drop {
            let label = self.account_status_label(account_id, &username);
            let duration = history::format_duration(duration_secs);
            let code_part = match exit_code {
                Some(c) => format!("code {c} · "),
                None => String::new(),
            };
            self.feedback = Some(Feedback::Error(format!(
                "Unexpected drop: {label} ({code_part}{duration})"
            )));
            self.dispatch_webhook(WebhookEvent::UnexpectedDrop {
                account_label: label,
                place_id,
                exit_code,
                duration,
            });
        }
    }

    fn record_history_entry(&mut self, record: SessionRecord) {
        let _ = history::append_record(&record);
        self.history_records.insert(0, record);
        self.history_records.truncate(MAX_HISTORY_ENTRIES);
    }

    fn record_launch_failure(
        &mut self,
        account_id: u64,
        username: String,
        place_id: u64,
        error: &str,
    ) {
        let now = history::unix_secs_now();
        let note = sanitize_history_note(error);
        self.record_history_entry(SessionRecord {
            account_id,
            username,
            place_id,
            started_at: now,
            ended_at: now,
            duration_secs: 0,
            exit_code: None,
            outcome: SessionOutcome::LaunchFailed,
            note: Some(note),
        });
    }

    fn poll_active_sessions(&mut self, ctx: &egui::Context) {
        let kill_tray_enabled = self.settings.kill_tray_roblox;
        let has_tracked_sessions = self
            .active_sessions
            .lock()
            .map(|s| !s.sessions.is_empty())
            .unwrap_or(false);
        if !has_tracked_sessions && !kill_tray_enabled {
            return;
        }
        match ACTIVE_SESSION_POLL_INTERVAL.checked_sub(self.last_session_poll.elapsed()) {
            Some(rem) => {
                ctx.request_repaint_after(rem);
                return;
            }
            None => {
                self.last_session_poll = Instant::now();
                ctx.request_repaint_after(ACTIVE_SESSION_POLL_INTERVAL);
            }
        }

        let mut completed = Vec::new();
        let mut to_kill_tray = Vec::new();
        let mut tracked_pids = HashSet::new();
        let mut needs_log_match = false;

        if let Ok(mut guard) = self.active_sessions.lock() {
            let state = &mut *guard;
            let mut remaining = Vec::with_capacity(state.sessions.len());
            for mut session in state.sessions.drain(..) {
                let pid = session.child.id();
                match session.child.try_wait() {
                    Ok(Some(status)) => {
                        self.seen_visible_roblox_pids.remove(&pid);
                        self.hidden_roblox_pids.remove(&pid);
                        state
                            .recently_exited
                            .insert(session.account_id, Instant::now());
                        let duration_secs = session.started_instant.elapsed().as_secs();
                        let ended_at = history::unix_secs_now();
                        let exit_code = status.code();
                        let outcome = history::classify_exit(exit_code);
                        completed.push((
                            SessionRecord {
                                account_id: session.account_id,
                                username: session.username,
                                place_id: session.place_id,
                                started_at: session.started_at,
                                ended_at,
                                duration_secs,
                                exit_code,
                                outcome,
                                note: None,
                            },
                            false,
                        ));
                    }
                    Ok(None) => {
                        let current_created_ms = window_mgr::process_created_ms(pid);
                        if session.started_ms.is_none() {
                            session.started_ms = current_created_ms;
                        }
                        let pid_matches =
                            window_mgr::same_process(session.started_ms, current_created_ms);
                        if pid_matches
                            && session.log_path.is_none()
                            && session.started_instant.elapsed() >= LOG_MATCH_INITIAL_DELAY
                        {
                            needs_log_match = true;
                        }
                        if kill_tray_enabled && pid_matches {
                            if window_mgr::process_has_visible_window(pid) {
                                session.seen_visible_window = true;
                                session.hidden_since = None;
                                self.seen_visible_roblox_pids
                                    .insert(pid, session.started_ms.or(current_created_ms));
                                self.hidden_roblox_pids.remove(&pid);
                                tracked_pids.insert(pid);
                                remaining.push(session);
                            } else if session.seen_visible_window {
                                let hidden_since =
                                    *session.hidden_since.get_or_insert_with(Instant::now);
                                if hidden_since.elapsed() >= TRAY_HIDE_GRACE {
                                    self.seen_visible_roblox_pids.remove(&pid);
                                    self.hidden_roblox_pids.remove(&pid);
                                    to_kill_tray.push(session);
                                } else {
                                    tracked_pids.insert(pid);
                                    remaining.push(session);
                                }
                            } else {
                                tracked_pids.insert(pid);
                                remaining.push(session);
                            }
                        } else {
                            session.hidden_since = None;
                            if pid_matches {
                                tracked_pids.insert(pid);
                            }
                            remaining.push(session);
                        }
                    }
                    Err(_) => {
                        self.seen_visible_roblox_pids.remove(&pid);
                        self.hidden_roblox_pids.remove(&pid);
                    }
                }
            }
            state.sessions = remaining;
        }

        if needs_log_match
            && let Some(logs_dir) = window_mgr::default_roblox_logs_dir()
        {
            resolve_missing_session_logs(&self.active_sessions, &logs_dir);
        }

        for mut session in to_kill_tray {
            let pid = session.child.id();
            if !window_mgr::same_process(session.started_ms, window_mgr::process_created_ms(pid)) {
                continue;
            }
            let _ = session.child.kill();
            let _ = session.child.wait();
            let duration_secs = session.started_instant.elapsed().as_secs();
            let ended_at = history::unix_secs_now();
            completed.push((
                SessionRecord {
                    account_id: session.account_id,
                    username: session.username,
                    place_id: session.place_id,
                    started_at: session.started_at,
                    ended_at,
                    duration_secs,
                    exit_code: Some(0),
                    outcome: SessionOutcome::NormalExit,
                    note: Some("Closed from system tray".to_string()),
                },
                true,
            ));
        }

        // Check ALL running RobloxPlayerBeta.exe processes so external or respawned tray
        // processes without a real visible game window are reliably closed too.
        let mut external_closed = 0usize;
        if kill_tray_enabled {
            if let Ok(all_pids) = window_mgr::list_roblox_pids() {
                let live_set: HashSet<u32> = all_pids.iter().copied().collect();
                self.seen_visible_roblox_pids
                    .retain(|pid, _| live_set.contains(pid));
                self.hidden_roblox_pids
                    .retain(|pid, _| live_set.contains(pid));

                for pid in all_pids {
                    if tracked_pids.contains(&pid) {
                        continue;
                    }
                    let current_created_ms = window_mgr::process_created_ms(pid);
                    if window_mgr::process_has_visible_window(pid) {
                        self.seen_visible_roblox_pids
                            .insert(pid, current_created_ms);
                        self.hidden_roblox_pids.remove(&pid);
                    } else {
                        let seen_same = self
                            .seen_visible_roblox_pids
                            .get(&pid)
                            .copied()
                            .is_some_and(|tracked| {
                                window_mgr::same_process(tracked, current_created_ms)
                            });
                        if !seen_same {
                            self.seen_visible_roblox_pids.remove(&pid);
                        }
                        let (hidden_since, tracked_created) = match self.hidden_roblox_pids.get(&pid)
                        {
                            Some(&(since, tracked))
                                if window_mgr::same_process(tracked, current_created_ms) =>
                            {
                                (since, tracked.or(current_created_ms))
                            }
                            _ => {
                                let now = Instant::now();
                                self.hidden_roblox_pids
                                    .insert(pid, (now, current_created_ms));
                                (now, current_created_ms)
                            }
                        };
                        let required_grace = if seen_same
                            || window_mgr::process_age(pid)
                                .is_some_and(|age| age >= TRAY_STARTUP_GRACE)
                        {
                            TRAY_HIDE_GRACE
                        } else {
                            TRAY_STARTUP_GRACE
                        };
                        if hidden_since.elapsed() >= required_grace
                            && window_mgr::same_process(
                                tracked_created,
                                window_mgr::process_created_ms(pid),
                            )
                            && window_mgr::terminate_process(pid)
                        {
                            self.seen_visible_roblox_pids.remove(&pid);
                            self.hidden_roblox_pids.remove(&pid);
                            external_closed = external_closed.saturating_add(1);
                        }
                    }
                }
            }
        } else {
            self.hidden_roblox_pids.clear();
        }

        for (rec, closed_from_tray) in completed {
            self.handle_completed_session(rec, closed_from_tray);
        }

        if external_closed == 1 {
            self.feedback = Some(Feedback::Info(
                "Closed 1 tray Roblox process.".to_string(),
            ));
        } else if external_closed > 1 {
            self.feedback = Some(Feedback::Info(format!(
                "Closed {external_closed} tray Roblox processes."
            )));
        }
    }

    fn clear_session_history(&mut self) {
        match history::clear_history() {
            Ok(()) => {
                self.history_records.clear();
                self.feedback = Some(Feedback::Info("Cleared session history.".to_string()));
            }
            Err(err) => {
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn all_user_ids(&self) -> Vec<u64> {
        self.accounts.iter().map(|a| a.user_id).collect()
    }

    fn start_avatar_fetch(&mut self, ctx: &egui::Context, user_ids: Vec<u64>) {
        if user_ids.is_empty() || self.pending_avatars.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        self.pending_avatars = Some(rx);

        thread::spawn(move || {
            let result = roblox::fetch_avatar_pngs(&user_ids).map(|pngs| {
                let mut decoded = HashMap::with_capacity(pngs.len());
                for (id, bytes) in pngs {
                    if let Ok(img) =
                        image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
                    {
                        let rgba = img.to_rgba8();
                        let resized = image::imageops::resize(
                            &rgba,
                            80,
                            80,
                            image::imageops::FilterType::Lanczos3,
                        );
                        let (w, h) = resized.dimensions();
                        decoded.insert(
                            id,
                            DecodedAvatar {
                                width: w as usize,
                                height: h as usize,
                                rgba: resized.into_raw(),
                            },
                        );
                    }
                }
                decoded
            });
            let _ = tx.send(result);
            repaint_ctx.request_repaint();
        });
    }

    fn start_presence_fetch(&mut self, ctx: &egui::Context, user_ids: Vec<u64>, manual: bool) {
        if user_ids.is_empty() || self.pending_presence.is_some() {
            return;
        }
        let mut candidates: Vec<(u64, String, String)> = self
            .accounts
            .iter()
            .filter(|a| self.session_states.get(&a.user_id).copied() != Some(SessionState::Invalid))
            .map(|a| (a.user_id, a.username.clone(), a.cookie.clone()))
            .collect();
        if candidates.is_empty() {
            if !manual {
                self.last_presence_refresh = Some(Instant::now());
                return;
            }
            candidates = self
                .accounts
                .iter()
                .map(|a| (a.user_id, a.username.clone(), a.cookie.clone()))
                .collect();
        }
        if candidates.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        self.pending_presence = Some(rx);

        thread::spawn(move || {
            let mut invalid_accounts = Vec::new();
            let mut result = Err("Presence lookup unavailable.".to_string());
            for (user_id, username, cookie) in &candidates {
                match roblox::fetch_presence(cookie, &user_ids) {
                    Ok(map) => {
                        result = Ok(map);
                        break;
                    }
                    Err(err) if is_expired_cookie_error(&err) => {
                        invalid_accounts.push((*user_id, username.clone()));
                        result = Err(err);
                    }
                    Err(err) => {
                        result = Err(err);
                        break;
                    }
                }
            }
            let _ = tx.send(PresenceFetchResult {
                map: result,
                invalid_accounts,
            });
            repaint_ctx.request_repaint();
        });
    }

    fn manual_refresh_cooldown_remaining(&self) -> Option<Duration> {
        let last = self.last_manual_refresh_at?;
        MANUAL_REFRESH_COOLDOWN.checked_sub(last.elapsed())
    }

    fn refresh_accounts_metadata(&mut self, ctx: &egui::Context, manual: bool) {
        let ids = self.all_user_ids();
        if ids.is_empty() {
            return;
        }
        if manual {
            if self.manual_refresh_cooldown_remaining().is_some() {
                return;
            }
            self.last_manual_refresh_at = Some(Instant::now());
        }
        self.start_presence_fetch(ctx, ids.clone(), manual);
        let missing_avatars: Vec<u64> = ids
            .into_iter()
            .filter(|id| !self.avatars.contains_key(id))
            .collect();
        self.start_avatar_fetch(ctx, missing_avatars);
    }

    fn cooldown_remaining(&self) -> Option<Duration> {
        let last = self.last_launch_at?;
        LAUNCH_COOLDOWN.checked_sub(last.elapsed())
    }

    fn start_validation(&mut self, ctx: &egui::Context) {
        let trimmed = self.cookie_input.trim().to_string();
        if trimmed.is_empty() {
            self.feedback = Some(Feedback::Error(
                "Paste a .ROBLOSECURITY cookie first.".to_string(),
            ));
            return;
        }

        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        self.pending_validation = Some(rx);
        self.feedback = Some(Feedback::Info("Validating cookie...".to_string()));

        thread::spawn(move || {
            let result = roblox::validate_cookie(&trimmed);
            let _ = tx.send(ValidationMessage {
                result,
                cookie: trimmed,
            });
            repaint_ctx.request_repaint();
        });
    }

    fn start_launch(&mut self, ctx: &egui::Context, account: &AccountRecord) {
        if self.pending_launch.is_some() || self.pending_bulk_launch.is_some() {
            return;
        }
        if let Some(remaining) = self.cooldown_remaining() {
            self.feedback = Some(Feedback::Info(format!(
                "Wait {}s before launching another account.",
                remaining.as_secs() + 1
            )));
            return;
        }

        self.sync_resolved_target_cache();
        let raw_input = self.target_input.trim().to_string();
        let parsed_target = if let Some(cached) = self.cached_target_for(&raw_input) {
            ParsedTarget::Direct(cached)
        } else {
            match roblox::parse_target(&raw_input) {
                Ok(t) => t,
                Err(err) => {
                    self.feedback = Some(Feedback::Error(err));
                    return;
                }
            }
        };

        let (tx, rx) = mpsc::channel();
        let repaint_ctx = ctx.clone();
        let user_id = account.user_id;
        let cookie = account.cookie.clone();
        let browser_tracker_id = account.browser_tracker_id.clone();
        let username = account.username.clone();
        let status_label = self.account_status_label(user_id, &username);
        let client_selection = self.settings.selected_client.clone();
        let custom_exe = self.settings.custom_roblox_exe.clone();
        let resource_limits = self.settings.resource_limits.clone();
        let pre_launch_isolation = self.settings.pre_launch_isolation;
        self.pending_launch = Some(rx);
        self.launching_user_id = Some(user_id);
        let initial_msg = match &parsed_target {
            ParsedTarget::ShareLink { .. } => "Resolving share link...".to_string(),
            ParsedTarget::Direct(_) => format!("Launching {status_label}..."),
        };
        self.feedback = Some(Feedback::Info(initial_msg));

        thread::spawn(move || {
            let target = match resolve_parsed_target(&cookie, parsed_target) {
                Ok(t) => t,
                Err(err) => {
                    let _ = tx.send(LaunchMessage {
                        user_id,
                        username,
                        raw_input,
                        cleaned_items: None,
                        resolved_target: None,
                        result: Err(err),
                    });
                    repaint_ctx.request_repaint();
                    return;
                }
            };

            let cleaned_items = if pre_launch_isolation {
                match isolation::clean_if_idle() {
                    Ok(CleanupOutcome::Cleaned {
                        files_removed,
                        dirs_removed,
                    }) if files_removed + dirs_removed > 0 => Some(files_removed + dirs_removed),
                    _ => None,
                }
            } else {
                None
            };

            let result = roblox::launch_account(
                &cookie,
                &browser_tracker_id,
                &target,
                &client_selection,
                custom_exe.as_deref(),
                &resource_limits,
            );
            let _ = tx.send(LaunchMessage {
                user_id,
                username,
                raw_input,
                cleaned_items,
                resolved_target: Some(target),
                result,
            });
            repaint_ctx.request_repaint();
        });
    }

    fn start_bulk_launch(&mut self, ctx: &egui::Context) {
        if self.pending_launch.is_some()
            || self.pending_bulk_launch.is_some()
            || self.active_rejoin.is_some()
        {
            return;
        }
        if let Some(remaining) = self.cooldown_remaining() {
            self.feedback = Some(Feedback::Info(format!(
                "Wait {}s before launching.",
                remaining.as_secs() + 1
            )));
            return;
        }

        self.sync_resolved_target_cache();
        let raw_input = self.target_input.trim().to_string();
        let parsed_target = if let Some(cached) = self.cached_target_for(&raw_input) {
            ParsedTarget::Direct(cached)
        } else {
            match roblox::parse_target(&raw_input) {
                Ok(t) => t,
                Err(err) => {
                    self.feedback = Some(Feedback::Error(err));
                    return;
                }
            }
        };

        let queue: Vec<(u64, String, String, String)> = self
            .accounts
            .iter()
            .filter(|a| self.selected_ids.contains(&a.user_id))
            .map(|a| {
                (
                    a.user_id,
                    a.username.clone(),
                    a.cookie.clone(),
                    a.browser_tracker_id.clone(),
                )
            })
            .collect();

        if queue.is_empty() {
            return;
        }

        let total = queue.len();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let repaint_ctx = ctx.clone();
        let client_selection = self.settings.selected_client.clone();
        let custom_exe = self.settings.custom_roblox_exe.clone();
        let resource_limits = self.settings.resource_limits.clone();
        let pre_launch_isolation = self.settings.pre_launch_isolation;
        let stagger_delay = Duration::from_secs(storage::clamp_bulk_delay_secs(
            self.settings.bulk_delay_secs,
        ));

        self.confirm_remove_id = None;
        self.bulk_saw_session_error = false;
        self.pending_bulk_launch = Some(rx);
        self.bulk_cancel_flag = Some(cancel);
        self.feedback = Some(Feedback::Info(format!("Starting bulk launch (0/{total})...")));

        thread::spawn(move || {
            let target = match parsed_target {
                ParsedTarget::Direct(t) => t,
                ParsedTarget::ShareLink { code, link_type } => {
                    let _ = tx.send(BulkLaunchEvent::ResolvingShareLink);
                    repaint_ctx.request_repaint();
                    let (first_id, first_name, first_cookie, _) = &queue[0];
                    match roblox::resolve_share_link(first_cookie, &code, &link_type) {
                        Ok(t) => t,
                        Err(error) => {
                            let _ = tx.send(BulkLaunchEvent::AccountError {
                                user_id: *first_id,
                                username: first_name.clone(),
                                place_id: 0,
                                error,
                            });
                            let _ = tx.send(BulkLaunchEvent::Completed {
                                launched: 0,
                                failed: total,
                                total,
                            });
                            repaint_ctx.request_repaint();
                            return;
                        }
                    }
                }
            };

            // Pre-launch access/playability check across selected accounts.
            if !cancel_worker.load(Ordering::Relaxed) {
                let _ = tx.send(BulkLaunchEvent::CheckingAccess { total });
                repaint_ctx.request_repaint();

                match servers::resolve_universe_id(target.place_id) {
                    Ok(universe_id) => {
                        for (user_id, username, cookie, _) in &queue {
                            if cancel_worker.load(Ordering::Relaxed) {
                                let _ = tx.send(BulkLaunchEvent::Canceled { launched: 0, total });
                                repaint_ctx.request_repaint();
                                return;
                            }
                            match servers::check_playability(cookie, universe_id) {
                                Ok(info) if info.is_playable => {}
                                Ok(info) => {
                                    let _ = tx.send(BulkLaunchEvent::AccessDenied {
                                        user_id: *user_id,
                                        username: username.clone(),
                                        status: info.playable_status,
                                    });
                                    repaint_ctx.request_repaint();
                                    return;
                                }
                                Err(err) if is_expired_cookie_error(&err) => {
                                    let _ = tx.send(BulkLaunchEvent::AccountError {
                                        user_id: *user_id,
                                        username: username.clone(),
                                        place_id: target.place_id,
                                        error: err,
                                    });
                                    let _ = tx.send(BulkLaunchEvent::Completed {
                                        launched: 0,
                                        failed: total,
                                        total,
                                    });
                                    repaint_ctx.request_repaint();
                                    return;
                                }
                                Err(err) => {
                                    let _ = tx.send(BulkLaunchEvent::AccessWarning(format!(
                                        "Access check skipped ({err}); continuing launch..."
                                    )));
                                    repaint_ctx.request_repaint();
                                    break;
                                }
                            }
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(BulkLaunchEvent::AccessWarning(format!(
                            "Access check skipped ({err}); continuing launch..."
                        )));
                        repaint_ctx.request_repaint();
                    }
                }
            }

            let _ = tx.send(BulkLaunchEvent::TargetResolved {
                raw_input,
                target: target.clone(),
            });
            repaint_ctx.request_repaint();

            let mut launched = 0usize;
            let mut failed = 0usize;

            if pre_launch_isolation
                && !cancel_worker.load(Ordering::Relaxed)
                && let Ok(CleanupOutcome::Cleaned {
                    files_removed,
                    dirs_removed,
                }) = isolation::clean_if_idle()
            {
                let items = files_removed + dirs_removed;
                if items > 0 {
                    let _ = tx.send(BulkLaunchEvent::IsolationCleaned { items });
                    repaint_ctx.request_repaint();
                }
            }

            for (idx, (user_id, username, cookie, browser_tracker_id)) in
                queue.into_iter().enumerate()
            {
                if cancel_worker.load(Ordering::Relaxed) {
                    let _ = tx.send(BulkLaunchEvent::Canceled { launched, total });
                    repaint_ctx.request_repaint();
                    return;
                }

                let step = idx + 1;
                let _ = tx.send(BulkLaunchEvent::Launching {
                    step,
                    total,
                    user_id,
                    username: username.clone(),
                });
                repaint_ctx.request_repaint();

                match roblox::launch_account(
                    &cookie,
                    &browser_tracker_id,
                    &target,
                    &client_selection,
                    custom_exe.as_deref(),
                    &resource_limits,
                ) {
                    Ok(outcome) => {
                        launched += 1;
                        let _ = tx.send(BulkLaunchEvent::AccountLaunched {
                            user_id,
                            username: username.clone(),
                            place_id: target.place_id,
                            child: outcome.child,
                        });
                        repaint_ctx.request_repaint();
                    }
                    Err(error) => {
                        failed += 1;
                        let _ = tx.send(BulkLaunchEvent::AccountError {
                            user_id,
                            username: username.clone(),
                            place_id: target.place_id,
                            error,
                        });
                        repaint_ctx.request_repaint();
                    }
                }

                let remaining_accounts = total - step;
                if remaining_accounts > 0 {
                    let wait_start = Instant::now();
                    let mut last_announced = u64::MAX;

                    while let Some(rem) = stagger_delay.checked_sub(wait_start.elapsed()) {
                        if cancel_worker.load(Ordering::Relaxed) {
                            let _ = tx.send(BulkLaunchEvent::Canceled { launched, total });
                            repaint_ctx.request_repaint();
                            return;
                        }

                        let secs = rem.as_secs() + u64::from(rem.subsec_millis() > 0);
                        if secs != last_announced {
                            last_announced = secs;
                            let _ = tx.send(BulkLaunchEvent::Waiting {
                                secs,
                                remaining_accounts,
                                total,
                            });
                            repaint_ctx.request_repaint();
                        }

                        thread::sleep(BULK_CANCEL_TICK.min(rem));
                    }
                }
            }

            let _ = tx.send(BulkLaunchEvent::Completed {
                launched,
                failed,
                total,
            });
            repaint_ctx.request_repaint();
        });
    }

    fn cancel_bulk_launch(&mut self) {
        if let Some(flag) = &self.bulk_cancel_flag {
            flag.store(true, Ordering::Relaxed);
            self.feedback = Some(Feedback::Info("Canceling bulk launch...".to_string()));
        }
    }

    fn poll_validation(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.pending_validation else {
            return;
        };

        match rx.try_recv() {
            Ok(msg) => {
                self.pending_validation = None;
                match msg.result {
                    Ok(user) => {
                        let user_id = user.user_id;
                        let username = user.username.clone();
                        let existing_account =
                            self.accounts.iter().find(|a| a.user_id == user_id);
                        let existing_pinned = existing_account.is_some_and(|a| a.pinned);
                        let browser_tracker_id = existing_account
                            .map(|a| a.browser_tracker_id.trim())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(storage::generate_browser_tracker_id);
                        let record = AccountRecord {
                            user_id,
                            username: user.username,
                            display_name: user.display_name,
                            cookie: msg.cookie,
                            pinned: existing_pinned,
                            browser_tracker_id,
                        };

                        let prev = self.accounts.clone();
                        if let Some(existing) =
                            self.accounts.iter_mut().find(|a| a.user_id == record.user_id)
                        {
                            *existing = record;
                        } else {
                            self.accounts.push(record);
                        }
                        self.sort_accounts_pinned_first();

                        match storage::save_accounts(&self.accounts) {
                            Ok(()) => {
                                self.cookie_input.clear();
                                self.show_add_drawer = false;
                                self.session_states.insert(user_id, SessionState::Valid);
                                self.moderation.remove(&user_id);
                                let display_label = self.account_status_label(user_id, &username);
                                self.feedback = Some(Feedback::Success(format!(
                                    "Saved account: {display_label}"
                                )));
                                if !self.avatars.contains_key(&user_id) {
                                    self.start_avatar_fetch(ctx, vec![user_id]);
                                }
                                let ids = self.all_user_ids();
                                self.start_presence_fetch(ctx, ids, false);
                            }
                            Err(err) => {
                                self.accounts = prev;
                                self.feedback = Some(Feedback::Error(err));
                            }
                        }
                    }
                    Err(err) => {
                        self.feedback = Some(Feedback::Error(err));
                    }
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.pending_validation = None;
                self.feedback = Some(Feedback::Error(
                    "Validation worker stopped unexpectedly.".to_string(),
                ));
            }
        }
    }

    fn poll_avatars(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.pending_avatars else {
            return;
        };

        match rx.try_recv() {
            Ok(Ok(decoded)) => {
                self.pending_avatars = None;
                for (user_id, avatar) in decoded {
                    let color_image = ColorImage::from_rgba_unmultiplied(
                        [avatar.width, avatar.height],
                        &avatar.rgba,
                    );
                    let handle = ctx.load_texture(
                        format!("avatar_{user_id}"),
                        color_image,
                        TextureOptions::LINEAR,
                    );
                    self.avatars.insert(user_id, handle);
                }
            }
            Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                self.pending_avatars = None;
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn poll_presence(&mut self) {
        let Some(rx) = &self.pending_presence else {
            return;
        };

        match rx.try_recv() {
            Ok(res) => {
                self.pending_presence = None;
                self.last_presence_refresh = Some(Instant::now());

                for (uid, uname) in &res.invalid_accounts {
                    self.mark_account_invalid(
                        *uid,
                        uname,
                        "Session expired or human check required.",
                    );
                }

                let invalid_labels: Vec<String> = res
                    .invalid_accounts
                    .iter()
                    .map(|(uid, uname)| self.account_status_label(*uid, uname))
                    .collect();

                match res.map {
                    Ok(map) => {
                        self.presence.extend(map);
                        if !invalid_labels.is_empty() {
                            self.feedback = Some(Feedback::Error(format!(
                                "{}: Session expired or human check required.",
                                invalid_labels.join(", ")
                            )));
                        }
                    }
                    Err(err) => {
                        if !invalid_labels.is_empty() {
                            self.feedback = Some(Feedback::Error(format!(
                                "{}: Session expired or human check required.",
                                invalid_labels.join(", ")
                            )));
                        } else {
                            self.feedback = Some(Feedback::Error(err));
                        }
                    }
                }
            }
            Err(TryRecvError::Disconnected) => {
                self.pending_presence = None;
                self.last_presence_refresh = Some(Instant::now());
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn poll_launch(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.pending_launch else {
            return;
        };

        match rx.try_recv() {
            Ok(msg) => {
                self.pending_launch = None;
                self.launching_user_id = None;
                self.last_launch_at = Some(Instant::now());
                let label = self.account_status_label(msg.user_id, &msg.username);
                match msg.result {
                    Ok(outcome) => {
                        self.session_states.insert(msg.user_id, SessionState::Valid);
                        if let Some(target) = &msg.resolved_target {
                            self.cache_resolved_target(&msg.raw_input, target.clone());
                            self.record_recent_launch(ctx, target);
                            if let Some(child) = outcome.child {
                                self.track_active_session(
                                    msg.user_id,
                                    msg.username.clone(),
                                    target.place_id,
                                    child,
                                );
                            }
                        }
                        if let Some(warn) = outcome.limit_warning {
                            self.feedback = Some(Feedback::Info(format!(
                                "Launched {label} (limits warning: {warn})"
                            )));
                        } else {
                            let summary = match msg.cleaned_items {
                                Some(items) => {
                                    format!("Launched {label} (isolated: cleaned {items})")
                                }
                                None => format!("Launched {label}"),
                            };
                            self.feedback = Some(Feedback::Success(summary));
                        }
                    }
                    Err(err) => {
                        let place_id = msg
                            .resolved_target
                            .as_ref()
                            .map(|t| t.place_id)
                            .unwrap_or(0);
                        self.record_launch_failure(
                            msg.user_id,
                            msg.username.clone(),
                            place_id,
                            &err,
                        );
                        if is_expired_cookie_error(&err) {
                            self.mark_account_invalid(
                                msg.user_id,
                                &msg.username,
                                "Session expired or human check required.",
                            );
                            self.feedback = Some(Feedback::Error(format!(
                                "{label}: Session expired or human check required."
                            )));
                        } else {
                            self.dispatch_webhook(WebhookEvent::LaunchFailed {
                                account_label: label,
                                place_id,
                                reason: sanitize_history_note(&err),
                            });
                            self.feedback = Some(Feedback::Error(err));
                        }
                    }
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.pending_launch = None;
                self.launching_user_id = None;
                self.feedback = Some(Feedback::Error(
                    "Launch worker stopped unexpectedly.".to_string(),
                ));
            }
        }
    }

    fn poll_bulk_launch(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.pending_bulk_launch {
            loop {
                match rx.try_recv() {
                    Ok(ev) => events.push(ev),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        let mut finished = false;
        for event in events {
            match event {
                BulkLaunchEvent::ResolvingShareLink => {
                    self.feedback = Some(Feedback::Info("Resolving share link...".to_string()));
                }
                BulkLaunchEvent::TargetResolved { raw_input, target } => {
                    self.cache_resolved_target(&raw_input, target.clone());
                    self.record_recent_launch(ctx, &target);
                }
                BulkLaunchEvent::CheckingAccess { total } => {
                    self.feedback = Some(Feedback::Info(format!(
                        "Checking access for {total} account{}...",
                        if total == 1 { "" } else { "s" }
                    )));
                }
                BulkLaunchEvent::AccessWarning(msg) => {
                    self.feedback = Some(Feedback::Info(msg));
                }
                BulkLaunchEvent::AccessDenied {
                    user_id,
                    username,
                    status,
                } => {
                    finished = true;
                    let label = self.account_status_label(user_id, &username);
                    self.feedback = Some(Feedback::Error(format!(
                        "Access denied for {label} ({status}). Bulk launch canceled."
                    )));
                }
                BulkLaunchEvent::IsolationCleaned { items } => {
                    self.feedback = Some(Feedback::Info(format!(
                        "Pre-launch isolation cleaned {items} cached item{}...",
                        if items == 1 { "" } else { "s" }
                    )));
                }
                BulkLaunchEvent::Launching {
                    step,
                    total,
                    user_id,
                    username,
                } => {
                    self.launching_user_id = Some(user_id);
                    let label = self.account_status_label(user_id, &username);
                    self.feedback = Some(Feedback::Info(format!(
                        "Launching {step}/{total} ({label})..."
                    )));
                }
                BulkLaunchEvent::AccountLaunched {
                    user_id,
                    username,
                    place_id,
                    child,
                } => {
                    self.session_states.insert(user_id, SessionState::Valid);
                    if let Some(child) = child {
                        self.track_active_session(user_id, username, place_id, child);
                    }
                }
                BulkLaunchEvent::Waiting {
                    secs,
                    remaining_accounts,
                    total,
                } => {
                    self.launching_user_id = None;
                    self.feedback = Some(Feedback::Info(format!(
                        "Waiting {secs}s before next account... ({remaining_accounts}/{total} remaining)"
                    )));
                }
                BulkLaunchEvent::AccountError {
                    user_id,
                    username,
                    place_id,
                    error,
                } => {
                    self.launching_user_id = None;
                    self.record_launch_failure(user_id, username.clone(), place_id, &error);
                    let label = self.account_status_label(user_id, &username);
                    if is_expired_cookie_error(&error) {
                        self.mark_account_invalid(
                            user_id,
                            &username,
                            "Session expired or human check required.",
                        );
                        self.bulk_saw_session_error = true;
                        self.feedback = Some(Feedback::Error(format!(
                            "{label}: Session expired or human check required."
                        )));
                    } else {
                        self.dispatch_webhook(WebhookEvent::LaunchFailed {
                            account_label: label.clone(),
                            place_id,
                            reason: sanitize_history_note(&error),
                        });
                        self.feedback = Some(Feedback::Error(format!("{label}: {error}")));
                    }
                }
                BulkLaunchEvent::Completed {
                    launched,
                    failed,
                    total,
                } => {
                    finished = true;
                    if launched > 0 {
                        self.last_launch_at = Some(Instant::now());
                    }
                    if !(self.bulk_saw_session_error && launched == 0) {
                        self.feedback = if failed == 0 {
                            Some(Feedback::Success(format!(
                                "Bulk launch complete ({launched}/{total})"
                            )))
                        } else if self.bulk_saw_session_error {
                            Some(Feedback::Error(format!(
                                "Bulk launch finished ({launched}/{total} launched; session expired or human check required)"
                            )))
                        } else {
                            Some(Feedback::Error(format!(
                                "Bulk launch finished ({launched}/{total} launched, {failed} failed)"
                            )))
                        };
                    }
                }
                BulkLaunchEvent::Canceled { launched, total } => {
                    finished = true;
                    if launched > 0 {
                        self.last_launch_at = Some(Instant::now());
                    }
                    self.feedback = Some(Feedback::Info(format!(
                        "Bulk launch canceled ({launched}/{total} launched)"
                    )));
                }
            }
        }

        if disconnected && !finished {
            finished = true;
            self.feedback = Some(Feedback::Error(
                "Bulk launch worker stopped unexpectedly.".to_string(),
            ));
        }

        if finished {
            self.pending_bulk_launch = None;
            self.bulk_cancel_flag = None;
            self.launching_user_id = None;
        }
    }

    fn remove_account(&mut self, user_id: u64) {
        let prev = self.accounts.clone();
        self.accounts.retain(|a| a.user_id != user_id);
        match storage::save_accounts(&self.accounts) {
            Ok(()) => {
                self.confirm_remove_id = None;
                self.selected_ids.remove(&user_id);
                self.avatars.remove(&user_id);
                self.presence.remove(&user_id);
                self.session_states.remove(&user_id);
                self.moderation.remove(&user_id);
                if self.friends_account_id == Some(user_id) {
                    self.friends_account_id = None;
                    self.friends_list.clear();
                    self.friends_loaded_for = None;
                }
                if self.friend_star_center_id == Some(user_id) {
                    self.friend_star_center_id = None;
                }
                self.feedback = Some(Feedback::Info("Account removed.".to_string()));
            }
            Err(err) => {
                self.accounts = prev;
                self.feedback = Some(Feedback::Error(err));
            }
        }
    }

    fn apply_window_action(
        &mut self,
        result: Result<usize, String>,
        singular: &str,
        plural: &str,
    ) {
        self.feedback = Some(match result {
            Ok(0) => Feedback::Info("No Roblox windows found.".to_string()),
            Ok(1) => Feedback::Success(singular.to_string()),
            Ok(n) => Feedback::Success(plural.replace("{n}", &n.to_string())),
            Err(err) => Feedback::Error(err),
        });
    }
}

impl Drop for MultiAccApp {
    fn drop(&mut self) {
        if let Some(active) = &self.active_rejoin {
            active.stop_flag.store(true, Ordering::Relaxed);
        }
        if let Some(cancel) = &self.bulk_cancel_flag {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(cancel) = &self.download_cancel_flag {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(cancel) = &self.make_friends_cancel_flag {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl eframe::App for MultiAccApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if !self.initial_fetch_started {
            self.initial_fetch_started = true;
            self.refresh_accounts_metadata(ui.ctx(), false);
            self.start_game_metadata_fetch(ui.ctx());
        }

        self.sync_resolved_target_cache();
        self.poll_validation(ui.ctx());
        self.poll_launch(ui.ctx());
        self.poll_bulk_launch(ui.ctx());
        self.poll_auto_rejoin();
        self.poll_portable_download();
        self.poll_manual_cleanup();
        self.poll_server_find();
        self.poll_game_metadata(ui.ctx());
        self.poll_friends_load();
        self.poll_player_lookup();
        self.poll_make_friends();
        self.poll_webhook_test();
        self.poll_session_check();
        self.poll_active_sessions(ui.ctx());
        self.poll_avatars(ui.ctx());
        self.poll_presence();
        theme::handle_window_resize(ui.ctx());

        if !self.accounts.is_empty()
            && self.pending_presence.is_none()
            && let Some(last) = self.last_presence_refresh
        {
            match PRESENCE_REFRESH_INTERVAL.checked_sub(last.elapsed()) {
                Some(rem) => ui.ctx().request_repaint_after(rem),
                None => {
                    let ids = self.all_user_ids();
                    self.start_presence_fetch(ui.ctx(), ids, false);
                }
            }
        }

        let manual_refresh_cd = self.manual_refresh_cooldown_remaining();
        if let Some(rem) = manual_refresh_cd {
            ui.ctx().request_repaint_after(rem);
        }

        let check_cd = self.check_cooldown_remaining();
        if let Some(rem) = check_cd {
            ui.ctx().request_repaint_after(rem);
        }

        let follow_cd = self.follow_lookup_cooldown_remaining();
        if let Some(rem) = follow_cd {
            ui.ctx().request_repaint_after(rem);
        }

        let friends_cd = self.friends_load_cooldown_remaining();
        if let Some(rem) = friends_cd {
            ui.ctx().request_repaint_after(rem);
        }

        let cooldown_remaining = self.cooldown_remaining();
        if cooldown_remaining.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }

        let p = theme::palette(self.settings.theme);

        // Sleek 36px frameless macOS title bar.
        egui::Panel::top("title_bar")
            .exact_size(36.0)
            .frame(
                Frame::NONE
                    .fill(p.bg_window)
                    .corner_radius(CornerRadius::ZERO)
                    .outer_margin(Margin::ZERO),
            )
            .show(ui, |ui| {
                let tb = theme::title_bar(ui, self.singleton.status(), self.settings.theme);
                if tb.retry_clicked {
                    self.singleton.retry();
                }
                if tb.toggle_theme {
                    self.toggle_theme(ui.ctx());
                }
            });

        // Comfortable bottom status bar (~34px min height, hairline top divider).
        egui::Panel::bottom("status_bar")
            .min_size(34.0)
            .frame(
                Frame::NONE
                    .fill(p.bg_window)
                    .corner_radius(CornerRadius::ZERO)
                    .outer_margin(Margin::ZERO),
            )
            .show(ui, |ui| {
                let rect = ui.max_rect();
                ui.painter().line_segment(
                    [
                        Pos2::new(rect.left(), rect.top() + 0.5),
                        Pos2::new(rect.right(), rect.top() + 0.5),
                    ],
                    Stroke::new(1.0, p.hairline),
                );

                Frame::NONE
                    .inner_margin(Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        let mut cancel_clicked = false;
                        let is_bulk_running = self.pending_bulk_launch.is_some();

                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing.x = 7.0;
                            let (dot_color, text, text_color) = match &self.feedback {
                                Some(Feedback::Success(msg)) => {
                                    (p.success, msg.as_str(), p.text_primary)
                                }
                                Some(Feedback::Info(msg)) => {
                                    (p.accent, msg.as_str(), p.text_secondary)
                                }
                                Some(Feedback::Error(msg)) => {
                                    (p.destructive, msg.as_str(), p.destructive)
                                }
                                None => (p.text_secondary, "Ready", p.text_secondary),
                            };

                            let (dot_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(6.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot_rect.center(), 3.0, dot_color);

                            if is_bulk_running {
                                let label_max_w = (ui.available_width() - 68.0).max(80.0);
                                ui.add_sized(
                                    Vec2::new(label_max_w, 16.0),
                                    egui::Label::new(
                                        RichText::new(text).color(text_color).size(11.5),
                                    )
                                    .truncate(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if theme::ghost_destructive_button(ui, "Cancel", true)
                                            .clicked()
                                        {
                                            cancel_clicked = true;
                                        }
                                    },
                                );
                            } else {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(text).color(text_color).size(11.5),
                                    )
                                    .truncate(),
                                );
                            }
                        });

                        if cancel_clicked {
                            self.cancel_bulk_launch();
                        }
                    });
            });

        // Main content canvas (#0F0F11) inside one unified global vertical ScrollArea.
        egui::CentralPanel::default()
            .frame(
                Frame::NONE
                    .fill(p.bg_window)
                    .corner_radius(CornerRadius::ZERO)
                    .outer_margin(Margin::ZERO),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(
                        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                    )
                    .show(ui, |ui| {
                        Frame::NONE
                            .inner_margin(Margin::symmetric(20, 16))
                            .show(ui, |ui| {
                let parsed_target = if self.target_input.trim().is_empty() {
                    None
                } else {
                    Some(roblox::parse_target(&self.target_input))
                };

                // --- LAUNCH TARGET ---
                let target_is_valid = matches!(parsed_target, Some(Ok(_)));
                let direct_target_opt = match &parsed_target {
                    Some(Ok(ParsedTarget::Direct(t))) => Some(t.clone()),
                    _ => None,
                };
                if direct_target_opt.is_none() {
                    self.show_save_vip_drawer = false;
                }

                let mut quick_favorite_place: Option<u64> = None;
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("LAUNCH TARGET")
                            .color(p.text_secondary)
                            .size(11.0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if let Some(dt) = &direct_target_opt {
                            let is_vip_or_job = dt.private_server_link_code.is_some()
                                || dt.game_instance_id.is_some();
                            let already_fav = self
                                .favorites
                                .favorites
                                .iter()
                                .any(|f| f.place_id == dt.place_id);
                            let btn_label = if self.show_save_vip_drawer {
                                "Cancel"
                            } else if is_vip_or_job || already_fav {
                                "+ Save Link"
                            } else {
                                "+ Favorite"
                            };
                            if theme::tinted_pill_button(
                                ui,
                                btn_label,
                                !self.show_save_vip_drawer,
                            )
                            .clicked()
                            {
                                if is_vip_or_job || already_fav {
                                    self.show_save_vip_drawer = !self.show_save_vip_drawer;
                                    if !self.show_save_vip_drawer {
                                        self.fav_vip_label_input.clear();
                                    }
                                } else {
                                    quick_favorite_place = Some(dt.place_id);
                                }
                            }
                        }

                        match &parsed_target {
                            Some(Ok(ParsedTarget::Direct(target))) => {
                                let (badge_text, badge_color) =
                                    if target.private_server_link_code.is_some() {
                                        (
                                            format!("Private Server · {}", target.place_id),
                                            p.accent,
                                        )
                                    } else if target.game_instance_id.is_some() {
                                        (format!("Server Job · {}", target.place_id), p.accent)
                                    } else {
                                        (format!("Place {}", target.place_id), p.success)
                                    };
                                ui.label(RichText::new(badge_text).color(badge_color).size(11.5));
                            }
                            Some(Ok(ParsedTarget::ShareLink { link_type, .. })) => {
                                ui.label(
                                    RichText::new(format!("Share Link ({link_type})"))
                                        .color(p.accent)
                                        .size(11.5),
                                );
                            }
                            Some(Err(_)) => {
                                ui.label(
                                    RichText::new("Invalid target link")
                                        .color(p.warning)
                                        .size(11.5),
                                );
                            }
                            None => {}
                        }
                    });
                });

                if let Some(place_id) = quick_favorite_place {
                    self.add_favorite_game(ui.ctx(), place_id, None);
                }

                ui.add_space(6.0);

                // Single rounded input field (no double card wrapper), Apple Blue focus ring.
                let target_id = Id::unique("launch_target_input");
                let target_focused = ui.memory(|m| m.has_focus(target_id));
                theme::input_frame(&p, p.bg_surface, target_focused, Margin::symmetric(12, 9))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let has_text = !self.target_input.is_empty();
                            let clear_reserve = if has_text { 26.0 } else { 0.0 };
                            let input_width = (ui.available_width() - clear_reserve).max(120.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut self.target_input)
                                    .id(target_id)
                                    .frame(Frame::NONE)
                                    .hint_text(
                                        RichText::new(
                                            "PlaceId, Roblox URL, VIP/Share link, or roblox:// deep link",
                                        )
                                        .color(p.text_secondary),
                                    )
                                    .desired_width(input_width),
                            );
                            if has_text
                                && theme::ghost_neutral_button(ui, "×", Vec2::new(6.0, 1.0))
                                    .on_hover_text("Clear target")
                                    .clicked()
                            {
                                self.target_input.clear();
                            }
                        });
                    });

                // Inline drawer for naming a VIP/server link under its game favorite.
                let save_vip_anim = ui.ctx().animate_bool_with_time(
                    Id::unique("drawer_save_vip_anim"),
                    self.show_save_vip_drawer && direct_target_opt.is_some(),
                    0.15,
                );
                if self.show_save_vip_drawer
                    && let Some(dt) = &direct_target_opt
                {
                    ui.add_space(6.0);
                    let vip_id = Id::unique("save_vip_label_input");
                    let vip_focused = ui.memory(|m| m.has_focus(vip_id));
                    let mut save_vip = false;
                    let mut cancel_vip = false;

                    theme::animated_card_frame(ui, &p, save_vip_anim, Margin::symmetric(12, 9), |ui| {
                        ui.horizontal(|ui| {
                            let input_width = (ui.available_width() - 142.0).max(120.0);
                            theme::input_frame(&p, 
                                p.bg_input_recessed,
                                vip_focused,
                                Margin::symmetric(10, 6),
                            )
                            .show(ui, |ui| {
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.fav_vip_label_input)
                                        .id(vip_id)
                                        .frame(Frame::NONE)
                                        .hint_text(
                                            RichText::new(
                                                "Link label (e.g. VIP Main, VIP Farm)",
                                            )
                                            .color(p.text_secondary),
                                        )
                                        .desired_width(input_width),
                                );
                                if resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                {
                                    save_vip = true;
                                }
                            });

                            let can_save = !self.fav_vip_label_input.trim().is_empty();
                            if theme::primary_button(ui, "Save", can_save).clicked() {
                                save_vip = true;
                            }
                            if theme::ghost_neutral_button(ui, "Cancel", Vec2::new(7.0, 5.0))
                                .clicked()
                            {
                                cancel_vip = true;
                            }
                        });
                    });

                    if save_vip {
                        let label = self.fav_vip_label_input.trim().to_string();
                        let target_str = self.target_input.trim().to_string();
                        self.add_favorite_game(
                            ui.ctx(),
                            dt.place_id,
                            Some(VipLink {
                                label,
                                target: target_str,
                            }),
                        );
                    } else if cancel_vip {
                        self.show_save_vip_drawer = false;
                        self.fav_vip_label_input.clear();
                    }
                }

                ui.add_space(10.0);

                // --- FAVORITES & RECENTS COLLAPSIBLE STRIP ---
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("FAVORITES")
                            .color(p.text_secondary)
                            .size(11.0),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let toggle_text = if self.show_favorites_drawer {
                            "Hide"
                        } else {
                            "Browse"
                        };
                        if theme::ghost_neutral_button(ui, toggle_text, Vec2::new(7.0, 2.5))
                            .clicked()
                        {
                            self.show_favorites_drawer = !self.show_favorites_drawer;
                            if self.show_favorites_drawer {
                                self.start_game_metadata_fetch(ui.ctx());
                            }
                        }

                        ui.label(
                            RichText::new(format!(
                                "{} saved · {} recent",
                                self.favorites.favorites.len(),
                                self.favorites.recents.len()
                            ))
                            .color(p.text_secondary)
                            .size(11.5),
                        );
                    });
                });

                let favorites_anim = ui.ctx().animate_bool_with_time(
                    Id::unique("drawer_favorites_anim"),
                    self.show_favorites_drawer,
                    0.15,
                );
                let fav_tab_t = ui.ctx().animate_bool_with_time(
                    Id::unique("favorites_tab_recents_anim"),
                    self.favorites_tab == FavoritesTab::Recents,
                    0.15,
                );
                if self.show_favorites_drawer {
                    ui.add_space(6.0);
                    let mut fill_target: Option<String> = None;
                    let mut remove_fav_place: Option<u64> = None;
                    let mut remove_vip: Option<(u64, usize)> = None;
                    let mut open_add_vip: Option<u64> = None;
                    let mut submit_inline_vip: Option<u64> = None;
                    let mut cancel_inline_vip = false;

                    theme::animated_card_frame(ui, &p, favorites_anim, Margin::symmetric(14, 10), |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if theme::mode_segment_button(
                                ui,
                                &format!("Favorites ({})", self.favorites.favorites.len()),
                                self.favorites_tab == FavoritesTab::Favorites,
                                true,
                            )
                            .clicked()
                            {
                                self.favorites_tab = FavoritesTab::Favorites;
                            }
                            if theme::mode_segment_button(
                                ui,
                                &format!("Recents ({})", self.favorites.recents.len()),
                                self.favorites_tab == FavoritesTab::Recents,
                                true,
                            )
                            .clicked()
                            {
                                self.favorites_tab = FavoritesTab::Recents;
                            }
                        });

                        ui.add_space(8.0);
                        let fav_tab_alpha = if self.favorites_tab == FavoritesTab::Recents {
                            0.35 + 0.65 * fav_tab_t
                        } else {
                            0.35 + 0.65 * (1.0 - fav_tab_t)
                        };
                        ui.multiply_opacity(fav_tab_alpha);

                        match self.favorites_tab {
                            FavoritesTab::Favorites => {
                                if self.favorites.favorites.is_empty() {
                                    ui.label(
                                        RichText::new(
                                            "No favorite games yet. Enter a PlaceId or link above and click + Favorite.",
                                        )
                                        .color(p.text_secondary)
                                        .size(11.5),
                                    );
                                } else {
                                    let fav_count = self.favorites.favorites.len();
                                    for (f_idx, fav) in self.favorites.favorites.iter().enumerate() {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 10.0;
                                            theme::draw_game_icon(
                                                ui,
                                                self.game_icons.get(&fav.place_id),
                                                &fav.name,
                                                34.0,
                                            );
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 1.0;
                                                ui.label(
                                                    RichText::new(&fav.name)
                                                        .color(p.text_primary)
                                                        .size(13.0),
                                                );
                                                ui.label(
                                                    RichText::new(format!("Place {}", fav.place_id))
                                                        .color(p.text_secondary)
                                                        .size(11.0),
                                                );
                                            });

                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing.x = 5.0;
                                                    if theme::ghost_destructive_button(
                                                        ui, "×", true,
                                                    )
                                                    .on_hover_text("Remove favorite")
                                                    .clicked()
                                                    {
                                                        remove_fav_place = Some(fav.place_id);
                                                    }
                                                    if theme::ghost_neutral_button(
                                                        ui,
                                                        "+ VIP",
                                                        Vec2::new(6.0, 3.0),
                                                    )
                                                    .on_hover_text("Add named VIP or server link")
                                                    .clicked()
                                                    {
                                                        open_add_vip = Some(fav.place_id);
                                                    }
                                                    if theme::tinted_pill_button(ui, "Use", true)
                                                        .clicked()
                                                    {
                                                        fill_target =
                                                            Some(fav.place_id.to_string());
                                                    }
                                                },
                                            );
                                        });

                                        if !fav.vip_links.is_empty() {
                                            ui.add_space(5.0);
                                            let cur = self.target_input.trim();
                                            ui.horizontal_wrapped(|ui| {
                                                ui.spacing_mut().item_spacing =
                                                    Vec2::new(6.0, 5.0);
                                                for (v_idx, vip) in
                                                    fav.vip_links.iter().enumerate()
                                                {
                                                    let is_active = cur == vip.target.trim();
                                                    let (clicked, removed) = theme::preset_pill(
                                                        ui,
                                                        &vip.label,
                                                        &vip.target,
                                                        is_active,
                                                    );
                                                    if clicked {
                                                        fill_target = Some(vip.target.clone());
                                                    }
                                                    if removed {
                                                        remove_vip = Some((fav.place_id, v_idx));
                                                    }
                                                }
                                            });
                                        }

                                        if self.adding_vip_for_place == Some(fav.place_id) {
                                            ui.add_space(6.0);
                                            let lbl_id = Id::unique("inline_vip_lbl");
                                            let tgt_id = Id::unique("inline_vip_tgt");
                                            let lbl_foc = ui.memory(|m| m.has_focus(lbl_id));
                                            let tgt_foc = ui.memory(|m| m.has_focus(tgt_id));

                                            ui.horizontal(|ui| {
                                                theme::input_frame(&p, 
                                                    p.bg_input_recessed,
                                                    lbl_foc,
                                                    Margin::symmetric(8, 5),
                                                )
                                                .show(ui, |ui| {
                                                    ui.add(
                                                        egui::TextEdit::singleline(
                                                            &mut self.fav_vip_label_input,
                                                        )
                                                        .id(lbl_id)
                                                        .frame(Frame::NONE)
                                                        .hint_text(
                                                            RichText::new("Label (VIP Main)")
                                                                .color(p.text_secondary),
                                                        )
                                                        .desired_width(105.0),
                                                    );
                                                });

                                                let rem_w = (ui.available_width() - 120.0).max(90.0);
                                                theme::input_frame(&p, 
                                                    p.bg_input_recessed,
                                                    tgt_foc,
                                                    Margin::symmetric(8, 5),
                                                )
                                                .show(ui, |ui| {
                                                    ui.add(
                                                        egui::TextEdit::singleline(
                                                            &mut self.fav_vip_target_input,
                                                        )
                                                        .id(tgt_id)
                                                        .frame(Frame::NONE)
                                                        .hint_text(
                                                            RichText::new("VIP / Share / Job link")
                                                                .color(p.text_secondary),
                                                        )
                                                        .desired_width(rem_w),
                                                    );
                                                });

                                                let can_add = !self
                                                    .fav_vip_label_input
                                                    .trim()
                                                    .is_empty()
                                                    && !self
                                                        .fav_vip_target_input
                                                        .trim()
                                                        .is_empty();
                                                if theme::primary_button(ui, "Add", can_add)
                                                    .clicked()
                                                {
                                                    submit_inline_vip = Some(fav.place_id);
                                                }
                                                if theme::ghost_neutral_button(
                                                    ui,
                                                    "×",
                                                    Vec2::new(5.0, 4.0),
                                                )
                                                .clicked()
                                                {
                                                    cancel_inline_vip = true;
                                                }
                                            });
                                        }

                                        if f_idx + 1 < fav_count {
                                            ui.add_space(6.0);
                                            let (sep, _) = ui.allocate_exact_size(
                                                Vec2::new(ui.available_width(), 1.0),
                                                egui::Sense::hover(),
                                            );
                                            ui.painter().line_segment(
                                                [sep.left_center(), sep.right_center()],
                                                Stroke::new(1.0, p.hairline),
                                            );
                                            ui.add_space(6.0);
                                        }
                                    }
                                }
                            }
                            FavoritesTab::Recents => {
                                if self.favorites.recents.is_empty() {
                                    ui.label(
                                        RichText::new(
                                            "No recent launches yet. Launch any game to record it here.",
                                        )
                                        .color(p.text_secondary)
                                        .size(11.5),
                                    );
                                } else {
                                    let rec_count = self.favorites.recents.len();
                                    for (r_idx, rec) in self.favorites.recents.iter().enumerate() {
                                        let is_vip = rec.target.contains("privateServerLinkCode")
                                            || rec.target.contains("linkCode");
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 10.0;
                                            theme::draw_game_icon(
                                                ui,
                                                self.game_icons.get(&rec.place_id),
                                                &rec.name,
                                                30.0,
                                            );
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 1.0;
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 6.0;
                                                    ui.label(
                                                        RichText::new(&rec.name)
                                                            .color(p.text_primary)
                                                            .size(12.5),
                                                    );
                                                    if is_vip {
                                                        theme::draw_tiny_badge(
                                                            ui,
                                                            "VIP",
                                                            p.accent,
                                                        );
                                                    } else if let Some(short) = &rec.job_id_short {
                                                        theme::draw_tiny_badge(
                                                            ui,
                                                            &format!("Job {short}"),
                                                            p.accent,
                                                        );
                                                    }
                                                });
                                                ui.label(
                                                    RichText::new(format!("Place {}", rec.place_id))
                                                        .color(p.text_secondary)
                                                        .size(11.0),
                                                );
                                            });

                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if theme::tinted_pill_button(ui, "Use", true)
                                                        .clicked()
                                                    {
                                                        fill_target = Some(rec.target.clone());
                                                    }
                                                },
                                            );
                                        });

                                        if r_idx + 1 < rec_count {
                                            ui.add_space(5.0);
                                            let (sep, _) = ui.allocate_exact_size(
                                                Vec2::new(ui.available_width(), 1.0),
                                                egui::Sense::hover(),
                                            );
                                            ui.painter().line_segment(
                                                [sep.left_center(), sep.right_center()],
                                                Stroke::new(1.0, p.hairline),
                                            );
                                            ui.add_space(5.0);
                                        }
                                    }
                                }
                            }
                        }
                    });

                    if let Some(target) = fill_target {
                        self.target_input = target;
                    }
                    if let Some(pid) = remove_fav_place {
                        self.remove_favorite_game(pid);
                    }
                    if let Some((pid, v_idx)) = remove_vip {
                        self.remove_vip_from_favorite(pid, v_idx);
                    }
                    if let Some(pid) = open_add_vip {
                        if self.adding_vip_for_place == Some(pid) {
                            self.adding_vip_for_place = None;
                        } else {
                            self.adding_vip_for_place = Some(pid);
                            self.fav_vip_label_input.clear();
                            self.fav_vip_target_input = self.target_input.trim().to_string();
                        }
                    }
                    if let Some(pid) = submit_inline_vip {
                        let lbl = self.fav_vip_label_input.clone();
                        let tgt = self.fav_vip_target_input.clone();
                        self.add_vip_to_favorite(pid, lbl, tgt);
                    } else if cancel_inline_vip {
                        self.adding_vip_for_place = None;
                    }
                }

                ui.add_space(14.0);

                // --- WINDOWS ACTION STRIP ---
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("WINDOWS")
                            .color(p.text_secondary)
                            .size(11.0),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if theme::secondary_pill_button(ui, "Minimize All").clicked() {
                            self.apply_window_action(
                                window_mgr::minimize_all(),
                                "Minimized 1 Roblox window.",
                                "Minimized {n} Roblox windows.",
                            );
                        }
                        if theme::secondary_pill_button(ui, "Bring Front").clicked() {
                            self.apply_window_action(
                                window_mgr::bring_all_to_front(),
                                "Brought 1 Roblox window to front.",
                                "Brought {n} Roblox windows to front.",
                            );
                        }
                        if theme::secondary_pill_button(ui, "Arrange Grid").clicked() {
                            self.apply_window_action(
                                window_mgr::arrange_in_grid(),
                                "Arranged 1 Roblox window in grid.",
                                "Arranged {n} Roblox windows in grid.",
                            );
                        }
                    });
                });

                ui.add_space(10.0);

                // --- CLIENT INDICATOR & COLLAPSIBLE VERSION MANAGER ---
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("CLIENT")
                            .color(p.text_secondary)
                            .size(11.0),
                    );

                    let (badge_label, badge_color) = match &self.resolved_client {
                        Ok(ResolvedClient::Custom(_)) => ("Custom".to_string(), p.accent),
                        Ok(ResolvedClient::Portable { version, .. }) => {
                            (format!("Portable ({version})"), p.accent)
                        }
                        Ok(ResolvedClient::Auto { label, .. }) => {
                            ((*label).to_string(), p.success)
                        }
                        Ok(ResolvedClient::UriFallback) => {
                            ("URI Fallback".to_string(), p.warning)
                        }
                        Err(_) => ("Client Missing".to_string(), p.destructive),
                    };

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let toggle_text = if self.show_client_drawer {
                            "Hide"
                        } else {
                            "Configure"
                        };
                        if theme::ghost_neutral_button(ui, toggle_text, Vec2::new(7.0, 2.5))
                            .clicked()
                        {
                            self.show_client_drawer = !self.show_client_drawer;
                            if self.show_client_drawer {
                                self.refresh_client_state();
                            }
                        }

                        ui.label(RichText::new(badge_label).color(badge_color).size(11.5));
                        if self.settings.pre_launch_isolation {
                            theme::draw_tiny_badge(ui, "Isolated", p.accent);
                        }
                        if let Some(limit_badge) = self.settings.resource_limits.header_badge() {
                            let badge_col = if self.settings.resource_limits.memory_mode
                                == MemoryLimitMode::HardCap
                            {
                                p.warning
                            } else {
                                p.accent
                            };
                            theme::draw_tiny_badge(ui, &limit_badge, badge_col);
                        }
                    });
                });

                let client_anim = ui.ctx().animate_bool_with_time(
                    Id::unique("drawer_client_anim"),
                    self.show_client_drawer,
                    0.15,
                );
                if self.show_client_drawer {
                    ui.add_space(6.0);
                    let client_input_id = Id::unique("custom_client_path_input");
                    let client_focused = ui.memory(|m| m.has_focus(client_input_id));
                    let is_downloading = self.pending_download.is_some();
                    let is_cleaning = self.pending_cleanup.is_some();
                    let mut new_selection: Option<ClientSelection> = None;
                    let mut save_clicked = false;
                    let mut clear_clicked = false;
                    let mut start_download = false;
                    let mut cancel_download = false;
                    let mut delete_version: Option<String> = None;
                    let mut toggle_isolation = false;
                    let mut toggle_kill_tray = false;
                    let mut run_kill_tray = false;
                    let mut run_clean_now = false;
                    let mut updated_limits = self.settings.resource_limits.clone();

                    theme::animated_card_frame(ui, &p, client_anim, Margin::symmetric(14, 10), |ui| {
                        // 1. Build selector pills (Auto / installed Portable builds / Custom).
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(6.0, 5.0);
                            if theme::mode_segment_button(
                                ui,
                                "Auto",
                                self.settings.selected_client == ClientSelection::Auto,
                                true,
                            )
                            .clicked()
                            {
                                new_selection = Some(ClientSelection::Auto);
                            }

                            for ver in &self.installed_versions {
                                let sel = ClientSelection::Portable(ver.version.clone());
                                let is_sel = self.settings.selected_client == sel;
                                if theme::mode_segment_button(
                                    ui,
                                    &format!("Portable ({})", ver.version),
                                    is_sel,
                                    true,
                                )
                                .clicked()
                                {
                                    new_selection = Some(sel);
                                }
                            }

                            if theme::mode_segment_button(
                                ui,
                                "Custom",
                                self.settings.selected_client == ClientSelection::Custom,
                                true,
                            )
                            .clicked()
                            {
                                new_selection = Some(ClientSelection::Custom);
                            }
                        });

                        ui.add_space(8.0);

                        // 2. Portable builds manager (Install Latest / Cancel + installed list).
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("PORTABLE BUILDS")
                                    .color(p.text_secondary)
                                    .size(10.5),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if is_downloading {
                                        if theme::ghost_destructive_button(ui, "Cancel", true)
                                            .clicked()
                                        {
                                            cancel_download = true;
                                        }
                                    } else if theme::tinted_pill_button(
                                        ui,
                                        "Install Latest Build",
                                        true,
                                    )
                                    .clicked()
                                    {
                                        start_download = true;
                                    }
                                },
                            );
                        });

                        if let Some((prog_text, fraction)) = &self.download_progress {
                            ui.add_space(5.0);
                            theme::draw_progress_bar(ui, *fraction);
                            ui.add_space(3.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(prog_text)
                                        .color(p.text_secondary)
                                        .size(11.0),
                                )
                                .truncate(),
                            );
                        }

                        if !self.installed_versions.is_empty() {
                            ui.add_space(4.0);
                            for ver in &self.installed_versions {
                                let is_active = self.settings.selected_client
                                    == ClientSelection::Portable(ver.version.clone());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&ver.version)
                                            .color(if is_active {
                                                p.text_primary
                                            } else {
                                                p.text_secondary
                                            })
                                            .size(11.5),
                                    );
                                    if is_active {
                                        theme::draw_tiny_badge(ui, "Active", p.accent);
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if theme::ghost_destructive_button(
                                                ui,
                                                "Delete",
                                                !is_downloading,
                                            )
                                            .clicked()
                                            {
                                                delete_version = Some(ver.version.clone());
                                            }
                                        },
                                    );
                                });
                            }
                        }

                        ui.add_space(8.0);

                        // 3. Custom .exe path input + Save / Clear.
                        ui.horizontal(|ui| {
                            let input_width = (ui.available_width() - 138.0).max(120.0);
                            theme::input_frame(&p, 
                                p.bg_input_recessed,
                                client_focused,
                                Margin::symmetric(10, 6),
                            )
                            .show(ui, |ui| {
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.custom_exe_input)
                                        .id(client_input_id)
                                        .frame(Frame::NONE)
                                        .hint_text(
                                            RichText::new(
                                                "Optional path to RobloxPlayerBeta.exe (custom build)",
                                            )
                                            .color(p.text_secondary),
                                        )
                                        .desired_width(input_width),
                                );
                                if resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                {
                                    save_clicked = true;
                                }
                            });

                            if theme::primary_button(ui, "Save", true).clicked() {
                                save_clicked = true;
                            }

                            let can_clear = self.settings.custom_roblox_exe.is_some()
                                || !self.custom_exe_input.trim().is_empty();
                            if ui
                                .add_enabled_ui(can_clear, |ui| {
                                    theme::ghost_neutral_button(ui, "Clear", Vec2::new(7.0, 5.0))
                                })
                                .inner
                                .clicked()
                            {
                                clear_clicked = true;
                            }
                        });

                        ui.add_space(5.0);
                        let resolved_hint = match &self.resolved_client {
                            Ok(ResolvedClient::Custom(p))
                            | Ok(ResolvedClient::Portable { path: p, .. })
                            | Ok(ResolvedClient::Auto { path: p, .. }) => {
                                format!("Resolved: {}", p.display())
                            }
                            Ok(ResolvedClient::UriFallback) => {
                                "No local RobloxPlayerBeta.exe found; falling back to roblox-player: URI."
                                    .to_string()
                            }
                            Err(err) => err.clone(),
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(resolved_hint)
                                    .color(p.text_secondary)
                                    .size(11.0),
                            )
                            .truncate(),
                        );

                        ui.add_space(8.0);

                        // 4. Pre-launch isolation toggle + manual Clean Now.
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("PRE-LAUNCH ISOLATION")
                                    .color(p.text_secondary)
                                    .size(10.5),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let clean_label = if is_cleaning {
                                        "Cleaning..."
                                    } else {
                                        "Clean Now"
                                    };
                                    if ui
                                        .add_enabled_ui(!is_cleaning, |ui| {
                                            theme::secondary_pill_button(ui, clean_label)
                                        })
                                        .inner
                                        .clicked()
                                    {
                                        run_clean_now = true;
                                    }

                                    let iso_label = if self.settings.pre_launch_isolation {
                                        "On"
                                    } else {
                                        "Off"
                                    };
                                    if theme::tinted_pill_button(
                                        ui,
                                        iso_label,
                                        self.settings.pre_launch_isolation,
                                    )
                                    .clicked()
                                    {
                                        toggle_isolation = true;
                                    }
                                },
                            );
                        });
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new(
                                "Clears local Roblox logs & cache only when 0 clients are running.",
                            )
                            .color(p.text_secondary)
                            .size(11.0),
                        );

                        ui.add_space(10.0);

                        // 4b. Auto-kill Roblox hidden in system tray.
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("KILL TRAY ROBLOX")
                                    .color(p.text_secondary)
                                    .size(10.5),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    if theme::secondary_pill_button(ui, "Kill Now").clicked() {
                                        run_kill_tray = true;
                                    }
                                    let tray_label = if self.settings.kill_tray_roblox {
                                        "On"
                                    } else {
                                        "Off"
                                    };
                                    if theme::tinted_pill_button(
                                        ui,
                                        tray_label,
                                        self.settings.kill_tray_roblox,
                                    )
                                    .clicked()
                                    {
                                        toggle_kill_tray = true;
                                    }
                                },
                            );
                        });
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new(
                                "Auto-terminates Roblox clients left hidden in the system tray for 3s+.",
                            )
                            .color(p.text_secondary)
                            .size(11.0),
                        );

                        ui.add_space(10.0);

                        // 5. Resource Limits (CPU Priority, CPU Hard Cap, Soft/Hard Memory Cap).
                        ui.label(
                            RichText::new("RESOURCE LIMITS")
                                .color(p.text_secondary)
                                .size(10.5),
                        );
                        ui.add_space(5.0);

                        // CPU Priority row
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("CPU Priority")
                                    .color(p.text_secondary)
                                    .size(11.5),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    if theme::mode_segment_button(
                                        ui,
                                        "Idle",
                                        updated_limits.cpu_priority == CpuPriority::Idle,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        updated_limits.cpu_priority = CpuPriority::Idle;
                                    }
                                    if theme::mode_segment_button(
                                        ui,
                                        "Below Normal",
                                        updated_limits.cpu_priority == CpuPriority::BelowNormal,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        updated_limits.cpu_priority = CpuPriority::BelowNormal;
                                    }
                                    if theme::mode_segment_button(
                                        ui,
                                        "Normal",
                                        updated_limits.cpu_priority == CpuPriority::Normal,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        updated_limits.cpu_priority = CpuPriority::Normal;
                                    }
                                },
                            );
                        });

                        ui.add_space(5.0);

                        // CPU Hard Cap row
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("CPU Cap")
                                    .color(p.text_secondary)
                                    .size(11.5),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    if updated_limits.cpu_cap_enabled {
                                        let pct = updated_limits.cpu_cap_percent;
                                        if theme::stepper_button(
                                            ui,
                                            "+",
                                            pct < MAX_CPU_CAP_PERCENT,
                                        )
                                        .clicked()
                                        {
                                            updated_limits.cpu_cap_percent =
                                                pct.saturating_add(5).min(MAX_CPU_CAP_PERCENT);
                                        }
                                        ui.label(
                                            RichText::new(format!("{pct}%"))
                                                .color(p.text_primary)
                                                .size(11.5),
                                        );
                                        if theme::stepper_button(
                                            ui,
                                            "−",
                                            pct > MIN_CPU_CAP_PERCENT,
                                        )
                                        .clicked()
                                        {
                                            updated_limits.cpu_cap_percent =
                                                pct.saturating_sub(5).max(MIN_CPU_CAP_PERCENT);
                                        }
                                    }
                                    let cap_label = if updated_limits.cpu_cap_enabled {
                                        "On"
                                    } else {
                                        "Off"
                                    };
                                    if theme::tinted_pill_button(
                                        ui,
                                        cap_label,
                                        updated_limits.cpu_cap_enabled,
                                    )
                                    .clicked()
                                    {
                                        updated_limits.cpu_cap_enabled =
                                            !updated_limits.cpu_cap_enabled;
                                    }
                                },
                            );
                        });

                        ui.add_space(5.0);

                        // Memory Limit row
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Memory Limit")
                                    .color(p.text_secondary)
                                    .size(11.5),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    if updated_limits.memory_mode != MemoryLimitMode::Off {
                                        let mb = updated_limits.memory_limit_mb;
                                        if theme::stepper_button(
                                            ui,
                                            "+",
                                            mb < MAX_MEMORY_LIMIT_MB,
                                        )
                                        .clicked()
                                        {
                                            updated_limits.memory_limit_mb =
                                                mb.saturating_add(128).min(MAX_MEMORY_LIMIT_MB);
                                        }
                                        ui.label(
                                            RichText::new(format!("{mb} MB"))
                                                .color(p.text_primary)
                                                .size(11.5),
                                        );
                                        if theme::stepper_button(
                                            ui,
                                            "−",
                                            mb > MIN_MEMORY_LIMIT_MB,
                                        )
                                        .clicked()
                                        {
                                            updated_limits.memory_limit_mb =
                                                mb.saturating_sub(128).max(MIN_MEMORY_LIMIT_MB);
                                        }
                                    }

                                    if theme::mode_segment_button(
                                        ui,
                                        "Hard Cap",
                                        updated_limits.memory_mode == MemoryLimitMode::HardCap,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        updated_limits.memory_mode = MemoryLimitMode::HardCap;
                                    }
                                    if theme::mode_segment_button(
                                        ui,
                                        "Soft Trim",
                                        updated_limits.memory_mode == MemoryLimitMode::SoftTrim,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        updated_limits.memory_mode = MemoryLimitMode::SoftTrim;
                                    }
                                    if theme::mode_segment_button(
                                        ui,
                                        "Off",
                                        updated_limits.memory_mode == MemoryLimitMode::Off,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        updated_limits.memory_mode = MemoryLimitMode::Off;
                                    }
                                },
                            );
                        });

                        if updated_limits.memory_mode == MemoryLimitMode::HardCap {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(
                                    "Warning: Hard RAM cap may crash Roblox if exceeded. Soft Trim is recommended.",
                                )
                                .color(p.warning)
                                .size(11.0),
                            );
                        }
                    });

                    if updated_limits != self.settings.resource_limits {
                        self.update_resource_limits(updated_limits);
                    }

                    if let Some(sel) = new_selection {
                        self.select_client(sel);
                    }
                    if start_download {
                        self.start_portable_download(ui.ctx());
                    } else if cancel_download {
                        self.cancel_portable_download();
                    }
                    if let Some(ver) = delete_version {
                        self.delete_portable_build(&ver);
                    }
                    if save_clicked {
                        self.save_custom_client_path();
                    } else if clear_clicked {
                        self.clear_custom_client_path();
                    }
                    if toggle_isolation {
                        self.toggle_pre_launch_isolation();
                    }
                    if toggle_kill_tray {
                        self.toggle_kill_tray_roblox();
                    }
                    if run_kill_tray {
                        self.run_kill_tray_now();
                    }
                    if run_clean_now {
                        self.start_manual_cleanup(ui.ctx());
                    }
                }

                ui.add_space(10.0);

                // --- AUTO REJOIN (AFK MONITOR) STRIP ---
                let is_rejoin_active = self.active_rejoin.is_some();
                let is_bulk_launching = self.pending_bulk_launch.is_some();
                let is_any_launching = self.pending_launch.is_some() || is_bulk_launching;
                let mut rejoin_mode_change: Option<RejoinMode> = None;
                let mut rejoin_interval_change: Option<u64> = None;
                let mut toggle_rejoin = false;

                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        RichText::new("AUTO REJOIN")
                            .color(p.text_secondary)
                            .size(11.0),
                    );

                    if let Some(active) = &self.active_rejoin {
                        let (dot_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(6.0), egui::Sense::hover());
                        if self.auto_rejoin_resolving {
                            ui.painter()
                                .circle_filled(dot_rect.center(), 3.0, p.accent);
                            ui.label(
                                RichText::new("Resolving share link...")
                                    .color(p.accent)
                                    .size(11.0),
                            );
                        } else {
                            ui.painter()
                                .circle_filled(dot_rect.center(), 3.0, p.success);

                            let mut status_text = match active.mode {
                                RejoinMode::OnDisconnect => {
                                    format!("Watching {} · On Disconnect", active.monitored_count)
                                }
                                RejoinMode::Timer => {
                                    let next_label = match active.next_timer_secs {
                                        Some(secs) if secs >= 60 => format!("{}m", secs.div_ceil(60)),
                                        Some(_) => "<1m".to_string(),
                                        None => "—".to_string(),
                                    };
                                    format!(
                                        "Watching {} · Next in {next_label}",
                                        active.monitored_count
                                    )
                                }
                            };
                            if active.rejoin_count > 0 {
                                status_text
                                    .push_str(&format!(" · Rejoins: {}", active.rejoin_count));
                            }
                            ui.label(RichText::new(status_text).color(p.success).size(11.0));
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        let can_start_rejoin = !self.selected_ids.is_empty()
                            && target_is_valid
                            && !is_any_launching;
                        let start_stop_resp =
                            theme::rejoin_action_button(ui, is_rejoin_active, can_start_rejoin);
                        let start_stop_resp = if !is_rejoin_active && !can_start_rejoin {
                            start_stop_resp.on_hover_text(
                                "Select at least 1 account and enter a valid Launch Target",
                            )
                        } else {
                            start_stop_resp
                        };
                        if start_stop_resp.clicked() {
                            toggle_rejoin = true;
                        }

                        if !is_rejoin_active {
                            if self.settings.rejoin_mode == RejoinMode::Timer {
                                let mins = storage::clamp_rejoin_interval_mins(
                                    self.settings.rejoin_interval_mins,
                                );
                                if theme::stepper_button(ui, "+", mins < MAX_REJOIN_INTERVAL_MINS)
                                    .on_hover_text("Increase timer interval (max 60m)")
                                    .clicked()
                                {
                                    rejoin_interval_change = Some(mins.saturating_add(1));
                                }
                                ui.label(
                                    RichText::new(format!("{mins}m"))
                                        .color(p.text_primary)
                                        .size(11.5),
                                );
                                if theme::stepper_button(ui, "−", mins > MIN_REJOIN_INTERVAL_MINS)
                                    .on_hover_text("Decrease timer interval (min 5m)")
                                    .clicked()
                                {
                                    rejoin_interval_change = Some(mins.saturating_sub(1));
                                }
                            }

                            if theme::mode_segment_button(
                                ui,
                                "Timer",
                                self.settings.rejoin_mode == RejoinMode::Timer,
                                true,
                            )
                            .clicked()
                            {
                                rejoin_mode_change = Some(RejoinMode::Timer);
                            }

                            if theme::mode_segment_button(
                                ui,
                                "On Disconnect",
                                self.settings.rejoin_mode == RejoinMode::OnDisconnect,
                                true,
                            )
                            .clicked()
                            {
                                rejoin_mode_change = Some(RejoinMode::OnDisconnect);
                            }
                        }
                    });
                });

                if let Some(mode) = rejoin_mode_change {
                    self.update_rejoin_mode(mode);
                }
                if let Some(mins) = rejoin_interval_change {
                    self.update_rejoin_interval_mins(mins);
                }
                if toggle_rejoin {
                    if is_rejoin_active {
                        self.stop_auto_rejoin();
                    } else {
                        self.start_auto_rejoin(ui.ctx());
                    }
                }

                ui.add_space(10.0);

                // --- SERVERS (PUBLIC SERVER FINDER) STRIP & DRAWER ---
                let direct_place_id = match &parsed_target {
                    Some(Ok(ParsedTarget::Direct(t))) => Some(t.place_id),
                    _ => None,
                };
                let is_finding_servers = self.pending_server_find.is_some();
                let mut new_server_mode: Option<ServerFindMode> = None;
                let mut trigger_server_find = false;
                let mut trigger_server_refetch = false;
                let mut pick_server_target: Option<String> = None;

                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("SERVERS")
                            .color(p.text_secondary)
                            .size(11.0),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let toggle_text = if self.show_servers_drawer {
                            "Hide"
                        } else {
                            "Find"
                        };
                        if theme::ghost_neutral_button(ui, toggle_text, Vec2::new(7.0, 2.5))
                            .clicked()
                        {
                            self.show_servers_drawer = !self.show_servers_drawer;
                        }

                        ui.label(
                            RichText::new(self.settings.server_find_mode.label())
                                .color(p.text_secondary)
                                .size(11.5),
                        );
                    });
                });

                let servers_anim = ui.ctx().animate_bool_with_time(
                    Id::unique("drawer_servers_anim"),
                    self.show_servers_drawer,
                    0.15,
                );
                if self.show_servers_drawer {
                    ui.add_space(6.0);
                    let group_size = self.selected_ids.len().max(1);

                    theme::animated_card_frame(ui, &p, servers_anim, Margin::symmetric(14, 10), |ui| {
                        // Mode segment pills
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                            let modes = [
                                ServerFindMode::BestFit,
                                ServerFindMode::Fullest,
                                ServerFindMode::Emptiest,
                                ServerFindMode::LowestPing,
                                ServerFindMode::Random,
                            ];
                            for mode in modes {
                                if theme::mode_segment_button(
                                    ui,
                                    mode.label(),
                                    self.settings.server_find_mode == mode,
                                    !is_finding_servers,
                                )
                                .clicked()
                                {
                                    new_server_mode = Some(mode);
                                }
                            }
                        });

                        ui.add_space(8.0);

                        // Find action row
                        ui.horizontal(|ui| {
                            let hint = if direct_place_id.is_some() {
                                format!("Needs ≥ {group_size} open slot{}", if group_size == 1 { "" } else { "s" })
                            } else {
                                "Enter a PlaceId or game URL above".to_string()
                            };
                            ui.label(RichText::new(hint).color(p.text_secondary).size(11.0));

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let btn_label = if is_finding_servers {
                                        "Searching...".to_string()
                                    } else {
                                        format!("Find Server (Group: {group_size})")
                                    };
                                    let can_find =
                                        direct_place_id.is_some() && !is_finding_servers;
                                    if theme::primary_button(ui, &btn_label, can_find).clicked() {
                                        trigger_server_find = true;
                                    }

                                    if let Some(pid) = direct_place_id
                                        && self.has_fresh_server_cache(pid)
                                        && !is_finding_servers
                                        && theme::ghost_neutral_button(
                                            ui,
                                            "Refetch",
                                            Vec2::new(7.0, 4.0),
                                        )
                                        .on_hover_text("Bypass 60s cache and fetch fresh servers")
                                        .clicked()
                                    {
                                        trigger_server_refetch = true;
                                    }
                                },
                            );
                        });

                        // Compact matching server results (up to 5)
                        if let Some(res_place_id) = self.server_results_place_id
                            && !self.server_results.is_empty()
                        {
                            ui.add_space(8.0);
                            let active_job_id = match &parsed_target {
                                Some(Ok(ParsedTarget::Direct(t))) => t.game_instance_id.as_deref(),
                                _ => None,
                            };
                            for srv in &self.server_results {
                                let is_selected_srv = active_job_id == Some(srv.id.as_str());
                                let short_id: String = srv.id.chars().take(8).collect();
                                let ping_str = match srv.ping {
                                    Some(p) => format!("{p}ms"),
                                    None => "—".to_string(),
                                };
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.label(
                                        RichText::new(format!(
                                            "{}/{}",
                                            srv.playing, srv.max_players
                                        ))
                                        .color(p.text_primary)
                                        .size(11.5),
                                    );
                                    ui.label(
                                        RichText::new(format!("· {ping_str} · {short_id}"))
                                            .color(p.text_secondary)
                                            .size(11.5),
                                    );
                                    if is_selected_srv {
                                        theme::draw_tiny_badge(ui, "Selected", p.accent);
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if !is_selected_srv
                                                && theme::ghost_neutral_button(
                                                    ui,
                                                    "Use",
                                                    Vec2::new(7.0, 2.5),
                                                )
                                                .clicked()
                                            {
                                                pick_server_target = Some(format!(
                                                    "roblox://experiences/start?placeId={res_place_id}&gameInstanceId={}",
                                                    srv.id
                                                ));
                                            }
                                        },
                                    );
                                });
                            }
                        }
                    });
                }

                if let Some(mode) = new_server_mode {
                    let group_size = self.selected_ids.len().max(1);
                    self.update_server_find_mode(mode, direct_place_id, group_size);
                }
                if trigger_server_refetch && let Some(place_id) = direct_place_id {
                    let group_size = self.selected_ids.len().max(1);
                    self.start_server_find(ui.ctx(), place_id, group_size, true);
                } else if trigger_server_find && let Some(place_id) = direct_place_id {
                    let group_size = self.selected_ids.len().max(1);
                    self.start_server_find(ui.ctx(), place_id, group_size, false);
                }
                if let Some(target_uri) = pick_server_target {
                    self.target_input = target_uri;
                    self.feedback = Some(Feedback::Info("Selected server JobId.".to_string()));
                }

                ui.add_space(10.0);

                // --- FRIENDS & FOLLOW PLAYERS COLLAPSIBLE STRIP ---
                let joinable_friends_count =
                    self.friends_list.iter().filter(|f| f.is_joinable()).count();
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("FRIENDS")
                            .color(p.text_secondary)
                            .size(11.0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let toggle_text = if self.show_friends_drawer {
                            "Hide"
                        } else {
                            "Browse"
                        };
                        if theme::ghost_neutral_button(ui, toggle_text, Vec2::new(7.0, 2.5))
                            .clicked()
                        {
                            self.show_friends_drawer = !self.show_friends_drawer;
                        }

                        let summary = if self.friends_loaded_for.is_some() {
                            format!(
                                "{joinable_friends_count} joinable · {} online",
                                self.friends_list.len()
                            )
                        } else {
                            "On-demand".to_string()
                        };
                        ui.label(RichText::new(summary).color(p.text_secondary).size(11.5));
                    });
                });

                let mut trigger_player_lookup = false;
                let mut trigger_friends_load = false;
                let mut selected_friends_acct: Option<u64> = None;
                let mut join_friend_target: Option<(String, String)> = None;
                let mut trigger_make_friends = false;
                let mut cancel_make_friends = false;
                let mut new_graph_mode: Option<FriendGraphMode> = None;
                let mut new_star_center: Option<u64> = None;
                let mut new_make_friends_delay: Option<u64> = None;

                let friends_anim = ui.ctx().animate_bool_with_time(
                    Id::unique("drawer_friends_anim"),
                    self.show_friends_drawer,
                    0.15,
                );
                if self.show_friends_drawer {
                    ui.add_space(6.0);
                    let is_looking_up = self.pending_player_lookup.is_some();
                    let is_loading_friends = self.pending_friends_load.is_some();
                    let is_making_friends = self.pending_make_friends.is_some();
                    let has_accounts = !self.accounts.is_empty();
                    let active_friends_uid = self.active_friends_account().map(|a| a.user_id);
                    let streamer_on = self.settings.streamer_mode;
                    let selected_for_graph: Vec<(usize, u64, String)> = self
                        .accounts
                        .iter()
                        .enumerate()
                        .filter(|(_, a)| self.selected_ids.contains(&a.user_id))
                        .map(|(i, a)| (i, a.user_id, a.username.clone()))
                        .collect();
                    let selected_graph_ids: Vec<u64> =
                        selected_for_graph.iter().map(|(_, id, _)| *id).collect();
                    let active_star_center = self
                        .friend_star_center_id
                        .filter(|id| selected_graph_ids.contains(id))
                        .or_else(|| selected_graph_ids.first().copied());
                    let planned_pairs_count = friends::build_friend_pairs(
                        &selected_graph_ids,
                        self.friend_graph_mode,
                        active_star_center,
                    )
                    .len();
                    let follow_input_id = Id::unique("follow_username_input");
                    let follow_focused = ui.memory(|m| m.has_focus(follow_input_id));

                    theme::animated_card_frame(ui, &p, friends_anim, Margin::symmetric(12, 10), |ui| {
                        // Follow by Username row
                        ui.horizontal(|ui| {
                            let input_width = (ui.available_width() - 92.0).max(120.0);
                            theme::input_frame(&p, 
                                p.bg_input_recessed,
                                follow_focused,
                                Margin::symmetric(10, 6),
                            )
                            .show(ui, |ui| {
                                let resp = ui.add_enabled(
                                    !is_looking_up && has_accounts,
                                    egui::TextEdit::singleline(&mut self.follow_username_input)
                                        .id(follow_input_id)
                                        .frame(Frame::NONE)
                                        .hint_text(
                                            RichText::new("Username to follow...")
                                                .color(p.text_secondary),
                                        )
                                        .desired_width(input_width),
                                );
                                if resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                    && follow_cd.is_none()
                                {
                                    trigger_player_lookup = true;
                                }
                            });

                            let can_find = has_accounts
                                && !is_looking_up
                                && follow_cd.is_none()
                                && !self.follow_username_input.trim().is_empty();
                            let find_label = if is_looking_up { "Finding..." } else { "Find" };
                            let find_tip = if let Some(rem) = follow_cd {
                                format!("Wait {}s before next lookup", rem.as_secs() + 1)
                            } else {
                                "Look up player's current server (on demand)".to_string()
                            };
                            if theme::primary_button(ui, find_label, can_find)
                                .on_hover_text(find_tip)
                                .clicked()
                            {
                                trigger_player_lookup = true;
                            }
                        });

                        ui.add_space(8.0);
                        let (sep_rect, _) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 1.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().line_segment(
                            [
                                Pos2::new(sep_rect.left(), sep_rect.center().y),
                                Pos2::new(sep_rect.right(), sep_rect.center().y),
                            ],
                            Stroke::new(1.0, p.hairline),
                        );
                        ui.add_space(8.0);

                        // Account selector + Load Friends row
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if self.accounts.is_empty() {
                                ui.label(
                                    RichText::new("Add a saved account to load friends.")
                                        .color(p.text_secondary)
                                        .size(11.5),
                                );
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                                    for (idx, acc) in self.accounts.iter().enumerate() {
                                        let pill_label = if streamer_on {
                                            format!("Account #{}", idx + 1)
                                        } else {
                                            format!("@{}", acc.username)
                                        };
                                        let selected = active_friends_uid == Some(acc.user_id);
                                        if theme::mode_segment_button(
                                            ui,
                                            &pill_label,
                                            selected,
                                            !is_loading_friends,
                                        )
                                        .clicked()
                                        {
                                            selected_friends_acct = Some(acc.user_id);
                                        }
                                    }
                                });
                            }

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let can_load = has_accounts
                                        && !is_loading_friends
                                        && friends_cd.is_none();
                                    let load_label = if is_loading_friends {
                                        "Loading..."
                                    } else {
                                        "Load Friends"
                                    };
                                    let load_tip = if let Some(rem) = friends_cd {
                                        format!(
                                            "Wait {}s before loading friends again",
                                            rem.as_secs() + 1
                                        )
                                    } else {
                                        "Fetch online/in-game friends on demand".to_string()
                                    };
                                    if theme::primary_button(ui, load_label, can_load)
                                        .on_hover_text(load_tip)
                                        .clicked()
                                    {
                                        trigger_friends_load = true;
                                    }
                                },
                            );
                        });

                        // Friends list body
                        ui.add_space(6.0);
                        if self.friends_loaded_for.is_none() {
                            ui.label(
                                RichText::new(
                                    "Click Load Friends to check online or in-game friends on demand.",
                                )
                                .color(p.text_secondary)
                                .size(11.5),
                            );
                        } else if self.friends_list.is_empty() {
                            ui.label(
                                RichText::new("No friends currently online or in game.")
                                    .color(p.text_secondary)
                                    .size(11.5),
                            );
                        } else {
                            for (f_idx, friend) in self.friends_list.iter().enumerate() {
                                let dot_color = match friend.presence {
                                    PresenceStatus::InGame => p.success,
                                    PresenceStatus::Online => p.accent,
                                    PresenceStatus::Studio => p.studio,
                                    PresenceStatus::Offline | PresenceStatus::Unknown => {
                                        p.text_secondary
                                    }
                                };
                                let friend_name = if streamer_on {
                                    format!("Friend #{}", f_idx + 1)
                                } else if friend.display_name.eq_ignore_ascii_case(&friend.username)
                                {
                                    format!("@{}", friend.username)
                                } else {
                                    format!("{} (@{})", friend.display_name, friend.username)
                                };
                                let status_str = if friend.is_joinable() {
                                    friend
                                        .last_location
                                        .clone()
                                        .unwrap_or_else(|| "In game".to_string())
                                } else {
                                    match friend.presence {
                                        PresenceStatus::InGame => {
                                            "In game (joins hidden)".to_string()
                                        }
                                        PresenceStatus::Studio => "Studio".to_string(),
                                        PresenceStatus::Online => "Online".to_string(),
                                        PresenceStatus::Offline | PresenceStatus::Unknown => {
                                            "Offline".to_string()
                                        }
                                    }
                                };

                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let (dot_rect, _) = ui.allocate_exact_size(
                                        Vec2::splat(6.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().circle_filled(dot_rect.center(), 3.0, dot_color);

                                    let max_info_w = (ui.available_width() - 62.0).max(100.0);
                                    ui.add_sized(
                                        Vec2::new(max_info_w, 18.0),
                                        egui::Label::new(
                                            RichText::new(format!("{friend_name} · {status_str}"))
                                                .color(p.text_primary)
                                                .size(11.5),
                                        )
                                        .truncate(),
                                    );

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if friend.is_joinable()
                                                && let (Some(pid), Some(gid)) =
                                                    (friend.place_id, friend.game_id.as_deref())
                                                && theme::tinted_pill_button(ui, "Join", true)
                                                    .clicked()
                                            {
                                                let uri = format!(
                                                    "roblox://experiences/start?placeId={pid}&gameInstanceId={gid}"
                                                );
                                                join_friend_target = Some((friend_name.clone(), uri));
                                            }
                                        },
                                    );
                                });
                            }
                        }

                        // Subtle divider + Make Friends (Mesh & Star) sub-section
                        ui.add_space(10.0);
                        let (mf_sep, _) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 1.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().line_segment(
                            [
                                Pos2::new(mf_sep.left(), mf_sep.center().y),
                                Pos2::new(mf_sep.right(), mf_sep.center().y),
                            ],
                            Stroke::new(1.0, p.hairline),
                        );
                        ui.add_space(8.0);

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "MAKE FRIENDS (SELECTED: {})",
                                    selected_for_graph.len()
                                ))
                                .color(p.text_secondary)
                                .size(10.5),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    if theme::mode_segment_button(
                                        ui,
                                        "Star",
                                        self.friend_graph_mode == FriendGraphMode::Star,
                                        !is_making_friends,
                                    )
                                    .on_hover_text("Connect selected accounts to one Center account")
                                    .clicked()
                                    {
                                        new_graph_mode = Some(FriendGraphMode::Star);
                                    }
                                    if theme::mode_segment_button(
                                        ui,
                                        "Mesh",
                                        self.friend_graph_mode == FriendGraphMode::Mesh,
                                        !is_making_friends,
                                    )
                                    .on_hover_text("Connect every selected account with each other")
                                    .clicked()
                                    {
                                        new_graph_mode = Some(FriendGraphMode::Mesh);
                                    }
                                },
                            );
                        });

                        if self.friend_graph_mode == FriendGraphMode::Star
                            && selected_for_graph.len() >= 2
                        {
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                                ui.label(
                                    RichText::new("Center:")
                                        .color(p.text_secondary)
                                        .size(11.5),
                                );
                                for (acct_idx, uid, uname) in &selected_for_graph {
                                    let pill_label = if streamer_on {
                                        format!("Account #{}", acct_idx + 1)
                                    } else {
                                        format!("@{uname}")
                                    };
                                    let is_center = active_star_center == Some(*uid);
                                    if theme::mode_segment_button(
                                        ui,
                                        &pill_label,
                                        is_center,
                                        !is_making_friends,
                                    )
                                    .clicked()
                                    {
                                        new_star_center = Some(*uid);
                                    }
                                }
                            });
                        }

                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            let delay = self.make_friends_delay_secs.clamp(
                                MIN_MAKE_FRIENDS_DELAY_SECS,
                                MAX_MAKE_FRIENDS_DELAY_SECS,
                            );
                            ui.label(
                                RichText::new("Delay:")
                                    .color(p.text_secondary)
                                    .size(11.5),
                            );
                            if theme::stepper_button(
                                ui,
                                "−",
                                !is_making_friends && delay > MIN_MAKE_FRIENDS_DELAY_SECS,
                            )
                            .clicked()
                            {
                                new_make_friends_delay = Some(delay.saturating_sub(1));
                            }
                            ui.label(
                                RichText::new(format!("{delay}s"))
                                    .color(p.text_primary)
                                    .size(11.5),
                            );
                            if theme::stepper_button(
                                ui,
                                "+",
                                !is_making_friends && delay < MAX_MAKE_FRIENDS_DELAY_SECS,
                            )
                            .clicked()
                            {
                                new_make_friends_delay = Some(delay.saturating_add(1));
                            }

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if is_making_friends {
                                        if theme::destructive_button(ui, "Cancel", true).clicked() {
                                            cancel_make_friends = true;
                                        }
                                    } else {
                                        let label = format!(
                                            "Connect ({planned_pairs_count} pair{})",
                                            if planned_pairs_count == 1 { "" } else { "s" }
                                        );
                                        let can_connect = planned_pairs_count > 0;
                                        if theme::primary_button(ui, &label, can_connect)
                                            .on_hover_text(if can_connect {
                                                "Send and accept friend requests between selected accounts"
                                            } else {
                                                "Select at least 2 accounts below"
                                            })
                                            .clicked()
                                        {
                                            trigger_make_friends = true;
                                        }
                                    }
                                },
                            );
                        });

                        if let Some(progress) = &self.make_friends_progress {
                            ui.add_space(5.0);
                            ui.label(
                                RichText::new(progress)
                                    .color(p.accent)
                                    .size(11.0),
                            );
                        }
                    });
                }

                if let Some(mode) = new_graph_mode {
                    self.friend_graph_mode = mode;
                }
                if let Some(center) = new_star_center {
                    self.friend_star_center_id = Some(center);
                }
                if let Some(delay) = new_make_friends_delay {
                    self.make_friends_delay_secs = delay.clamp(
                        MIN_MAKE_FRIENDS_DELAY_SECS,
                        MAX_MAKE_FRIENDS_DELAY_SECS,
                    );
                }
                if cancel_make_friends {
                    self.cancel_make_friends();
                } else if trigger_make_friends {
                    self.start_make_friends(ui.ctx());
                }

                if let Some(uid) = selected_friends_acct {
                    self.friends_account_id = Some(uid);
                    if self.friends_loaded_for != Some(uid) {
                        self.friends_list.clear();
                        self.friends_loaded_for = None;
                    }
                }
                if trigger_player_lookup {
                    self.start_player_lookup(ui.ctx());
                }
                if trigger_friends_load {
                    self.start_friends_load(ui.ctx());
                }
                if let Some((who, uri)) = join_friend_target {
                    self.target_input = uri;
                    self.feedback = Some(Feedback::Success(format!(
                        "Set Launch Target to {who}'s server."
                    )));
                }

                ui.add_space(10.0);

                // --- SESSION HISTORY & DROP REPORT COLLAPSIBLE STRIP ---
                let drop_summary = history::compute_drop_summary(&self.history_records);
                let active_count = self
                    .active_sessions
                    .lock()
                    .map(|s| s.sessions.len())
                    .unwrap_or(0);
                let mut clear_history_clicked = false;
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("HISTORY")
                            .color(p.text_secondary)
                            .size(11.0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let toggle_text = if self.show_history_drawer {
                            "Hide"
                        } else {
                            "View"
                        };
                        if theme::ghost_neutral_button(ui, toggle_text, Vec2::new(7.0, 2.5))
                            .clicked()
                        {
                            self.show_history_drawer = !self.show_history_drawer;
                        }

                        let mut summary = format!(
                            "{} session{} · {} drop{}",
                            drop_summary.total_sessions,
                            if drop_summary.total_sessions == 1 { "" } else { "s" },
                            drop_summary.unexpected_drops,
                            if drop_summary.unexpected_drops == 1 { "" } else { "s" },
                        );
                        if active_count > 0 {
                            summary.push_str(&format!(" · Active: {active_count}"));
                        }
                        let summary_color = if drop_summary.unexpected_drops > 0 {
                            p.warning
                        } else {
                            p.text_secondary
                        };
                        ui.label(RichText::new(summary).color(summary_color).size(11.5));
                    });
                });

                let history_anim = ui.ctx().animate_bool_with_time(
                    Id::unique("drawer_history_anim"),
                    self.show_history_drawer,
                    0.15,
                );
                if self.show_history_drawer {
                    ui.add_space(6.0);
                    theme::animated_card_frame(ui, &p, history_anim, Margin::symmetric(12, 10), |ui| {
                        // Drop Report summary header + filter pills + Clear
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            ui.label(
                                RichText::new(format!(
                                    "Total: {} · Normal: {} · Drops: {} · Failed: {} · Active: {}",
                                    drop_summary.total_sessions,
                                    drop_summary.normal_exits,
                                    drop_summary.unexpected_drops,
                                    drop_summary.launch_failures,
                                    active_count
                                ))
                                .color(p.text_secondary)
                                .size(11.0),
                            );
                        });

                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if theme::mode_segment_button(
                                ui,
                                "All",
                                self.history_filter == HistoryFilter::All,
                                true,
                            )
                            .clicked()
                            {
                                self.history_filter = HistoryFilter::All;
                            }
                            if theme::mode_segment_button(
                                ui,
                                "Drops Only",
                                self.history_filter == HistoryFilter::DropsOnly,
                                true,
                            )
                            .clicked()
                            {
                                self.history_filter = HistoryFilter::DropsOnly;
                            }

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if theme::ghost_destructive_button(
                                        ui,
                                        "Clear",
                                        !self.history_records.is_empty(),
                                    )
                                    .on_hover_text("Clear saved session history")
                                    .clicked()
                                    {
                                        clear_history_clicked = true;
                                    }
                                },
                            );
                        });

                        ui.add_space(6.0);
                        let filtered: Vec<&SessionRecord> = self
                            .history_records
                            .iter()
                            .filter(|r| match self.history_filter {
                                HistoryFilter::All => true,
                                HistoryFilter::DropsOnly => {
                                    r.outcome == SessionOutcome::UnexpectedDrop
                                }
                            })
                            .take(25)
                            .collect();

                        if filtered.is_empty() {
                            let empty_msg = match self.history_filter {
                                HistoryFilter::All => {
                                    "No session history recorded yet. Launch a client to start tracking."
                                }
                                HistoryFilter::DropsOnly => "No unexpected drops recorded.",
                            };
                            ui.label(
                                RichText::new(empty_msg)
                                    .color(p.text_secondary)
                                    .size(11.5),
                            );
                        } else {
                            for rec in filtered {
                                let acct_label =
                                    self.account_status_label(rec.account_id, &rec.username);
                                let place_str = if rec.place_id > 0 {
                                    format!("Place {}", rec.place_id)
                                } else {
                                    "Target unresolved".to_string()
                                };
                                let dur_str = history::format_duration(rec.duration_secs);
                                let code_str = match rec.exit_code {
                                    Some(code) => format!(" · code {code}"),
                                    None => String::new(),
                                };

                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let max_w = (ui.available_width() - 62.0).max(120.0);
                                    ui.add_sized(
                                        Vec2::new(max_w, 18.0),
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{acct_label} · {place_str} · {dur_str}{code_str}"
                                            ))
                                            .color(p.text_primary)
                                            .size(11.5),
                                        )
                                        .truncate(),
                                    );

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| match rec.outcome {
                                            SessionOutcome::NormalExit => {
                                                theme::draw_tiny_badge(ui, "Normal", p.success);
                                            }
                                            SessionOutcome::UnexpectedDrop => {
                                                theme::draw_tiny_badge(
                                                    ui,
                                                    "Drop",
                                                    p.destructive,
                                                );
                                            }
                                            SessionOutcome::LaunchFailed => {
                                                let badge = theme::draw_tiny_badge(
                                                    ui,
                                                    "Failed",
                                                    p.warning,
                                                );
                                                if let Some(note) = &rec.note {
                                                    badge.on_hover_text(note);
                                                }
                                            }
                                        },
                                    );
                                });
                            }
                        }
                    });
                }

                if clear_history_clicked {
                    self.clear_session_history();
                }

                ui.add_space(10.0);

                // --- DISCORD WEBHOOK ALERTS COLLAPSIBLE STRIP ---
                let webhook_configured = self.webhook_url.is_some();
                let alerts_active = self.settings.webhook_enabled && webhook_configured;
                let mut toggle_alerts_enabled = false;
                let mut save_webhook_clicked = false;
                let mut test_webhook_clicked = false;
                let mut clear_webhook_clicked = false;

                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("ALERTS")
                            .color(p.text_secondary)
                            .size(11.0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let toggle_text = if self.show_alerts_drawer {
                            "Hide"
                        } else {
                            "Configure"
                        };
                        if theme::ghost_neutral_button(ui, toggle_text, Vec2::new(7.0, 2.5))
                            .clicked()
                        {
                            self.show_alerts_drawer = !self.show_alerts_drawer;
                        }

                        let (status_text, status_color) = if alerts_active {
                            ("Active", p.success)
                        } else {
                            ("Off", p.text_secondary)
                        };
                        ui.label(RichText::new(status_text).color(status_color).size(11.5));
                    });
                });

                let alerts_anim = ui.ctx().animate_bool_with_time(
                    Id::unique("drawer_alerts_anim"),
                    self.show_alerts_drawer,
                    0.15,
                );
                if self.show_alerts_drawer {
                    ui.add_space(6.0);
                    let is_testing_webhook = self.pending_webhook_test.is_some();
                    let webhook_input_id = Id::unique("discord_webhook_input");
                    let webhook_focused = ui.memory(|m| m.has_focus(webhook_input_id));

                    theme::animated_card_frame(ui, &p, alerts_anim, Margin::symmetric(12, 10), |ui| {
                        ui.horizontal(|ui| {
                            let (cfg_label, cfg_color) = if webhook_configured {
                                ("Discord Webhook: Configured (encrypted)", p.success)
                            } else {
                                ("Discord Webhook: Not configured", p.text_secondary)
                            };
                            ui.label(RichText::new(cfg_label).color(cfg_color).size(11.5));

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let en_label = if self.settings.webhook_enabled {
                                        "Enabled: On"
                                    } else {
                                        "Enabled: Off"
                                    };
                                    if theme::tinted_pill_button(
                                        ui,
                                        en_label,
                                        self.settings.webhook_enabled,
                                    )
                                    .clicked()
                                    {
                                        toggle_alerts_enabled = true;
                                    }
                                },
                            );
                        });

                        ui.add_space(7.0);

                        ui.horizontal(|ui| {
                            let input_width = (ui.available_width() - 80.0).max(120.0);
                            theme::input_frame(&p, 
                                p.bg_input_recessed,
                                webhook_focused,
                                Margin::symmetric(10, 6),
                            )
                            .show(ui, |ui| {
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.webhook_input)
                                        .id(webhook_input_id)
                                        .frame(Frame::NONE)
                                        .password(true)
                                        .hint_text(
                                            RichText::new(
                                                "https://discord.com/api/webhooks/...",
                                            )
                                            .color(p.text_secondary),
                                        )
                                        .desired_width(input_width),
                                );
                                if resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                    && !self.webhook_input.trim().is_empty()
                                {
                                    save_webhook_clicked = true;
                                }
                            });

                            let can_save = !self.webhook_input.trim().is_empty();
                            if theme::primary_button(ui, "Save", can_save).clicked() {
                                save_webhook_clicked = true;
                            }
                        });

                        ui.add_space(7.0);

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let test_label = if is_testing_webhook {
                                "Testing..."
                            } else {
                                "Test Webhook"
                            };
                            if ui
                                .add_enabled_ui(
                                    webhook_configured && !is_testing_webhook,
                                    |ui| theme::secondary_pill_button(ui, test_label),
                                )
                                .inner
                                .clicked()
                            {
                                test_webhook_clicked = true;
                            }

                            if theme::ghost_destructive_button(
                                ui,
                                "Clear",
                                webhook_configured && !is_testing_webhook,
                            )
                            .clicked()
                            {
                                clear_webhook_clicked = true;
                            }

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new("DPAPI encrypted · Zero cookies sent")
                                            .color(p.text_secondary)
                                            .size(10.5),
                                    );
                                },
                            );
                        });
                    });
                }

                if toggle_alerts_enabled {
                    self.toggle_webhook_enabled();
                }
                if save_webhook_clicked {
                    self.save_webhook_config();
                }
                if test_webhook_clicked {
                    self.start_webhook_test(ui.ctx());
                }
                if clear_webhook_clicked {
                    self.clear_webhook_config();
                }

                ui.add_space(14.0);

                // --- ACCOUNTS HEADER ---
                let mut toggle_streamer = false;
                let mut trigger_session_check = false;

                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    let header = if self.accounts.is_empty() {
                        "ACCOUNTS".to_string()
                    } else {
                        format!("ACCOUNTS ({})", self.accounts.len())
                    };
                    ui.label(RichText::new(header).color(p.text_secondary).size(11.0));

                    if self.accounts.len() >= 2 {
                        let all_selected = self.selected_ids.len() == self.accounts.len();
                        let select_label = if all_selected { "Clear" } else { "Select All" };
                        if ui
                            .add_enabled_ui(!is_bulk_launching, |ui| {
                                theme::ghost_neutral_button(
                                    ui,
                                    select_label,
                                    Vec2::new(7.0, 2.5),
                                )
                            })
                            .inner
                            .clicked()
                        {
                            if all_selected {
                                self.selected_ids.clear();
                            } else {
                                self.selected_ids = self.all_user_ids().into_iter().collect();
                            }
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let toggle_label = if self.show_add_drawer {
                            "Hide"
                        } else {
                            "+ Add Account"
                        };
                        if theme::tinted_pill_button(ui, toggle_label, !self.show_add_drawer)
                            .clicked()
                        {
                            self.show_add_drawer = !self.show_add_drawer;
                        }

                        if theme::streamer_toggle_pill(ui, self.settings.streamer_mode)
                            .on_hover_text("Mask account names, IDs, and avatars on screen")
                            .clicked()
                        {
                            toggle_streamer = true;
                        }

                        if !self.accounts.is_empty() {
                            let is_refreshing =
                                self.pending_presence.is_some() || self.pending_avatars.is_some();
                            let can_refresh = !is_refreshing && manual_refresh_cd.is_none();
                            let refresh_label = if is_refreshing {
                                "Refreshing..."
                            } else {
                                "Refresh"
                            };
                            if ui
                                .add_enabled_ui(can_refresh, |ui| {
                                    theme::ghost_neutral_button(
                                        ui,
                                        refresh_label,
                                        Vec2::new(7.0, 3.5),
                                    )
                                })
                                .inner
                                .clicked()
                            {
                                self.refresh_accounts_metadata(ui.ctx(), true);
                            }

                            let is_checking = self.pending_session_check.is_some();
                            let can_check = !is_checking && check_cd.is_none();
                            let check_label = if is_checking { "Checking..." } else { "Check" };
                            let check_tip = if let Some(rem) = check_cd {
                                format!(
                                    "Wait {}s before checking again",
                                    rem.as_secs() + 1
                                )
                            } else {
                                "Check saved session validity and moderation status".to_string()
                            };
                            if ui
                                .add_enabled_ui(can_check, |ui| {
                                    theme::ghost_neutral_button(
                                        ui,
                                        check_label,
                                        Vec2::new(7.0, 3.5),
                                    )
                                })
                                .inner
                                .on_hover_text(check_tip)
                                .clicked()
                            {
                                trigger_session_check = true;
                            }
                        }
                    });
                });

                if toggle_streamer {
                    self.toggle_streamer_mode();
                }
                if trigger_session_check {
                    self.start_session_check(ui.ctx());
                }

                // --- COLLAPSIBLE ADD ACCOUNT DRAWER ---
                let add_anim = ui.ctx().animate_bool_with_time(
                    Id::unique("drawer_add_anim"),
                    self.show_add_drawer,
                    0.15,
                );
                if self.show_add_drawer {
                    ui.add_space(8.0);
                    let is_validating = self.pending_validation.is_some();
                    let mut submit = false;
                    let cookie_id = Id::unique("cookie_input");
                    let cookie_focused = ui.memory(|m| m.has_focus(cookie_id));

                    theme::animated_card_frame(ui, &p, add_anim, Margin::symmetric(14, 12), |ui| {
                        ui.horizontal(|ui| {
                            let input_width = (ui.available_width() - 148.0).max(120.0);
                            theme::input_frame(&p, 
                                p.bg_input_recessed,
                                cookie_focused,
                                Margin::symmetric(10, 7),
                            )
                            .show(ui, |ui| {
                                let response = ui.add_enabled(
                                    !is_validating,
                                    egui::TextEdit::singleline(&mut self.cookie_input)
                                        .id(cookie_id)
                                        .frame(Frame::NONE)
                                        .password(true)
                                        .hint_text(
                                            RichText::new("Paste .ROBLOSECURITY cookie")
                                                .color(p.text_secondary),
                                        )
                                        .desired_width(input_width),
                                );
                                if response.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                {
                                    submit = true;
                                }
                            });

                            let can_submit =
                                !is_validating && !self.cookie_input.trim().is_empty();
                            let btn_label = if is_validating {
                                "Validating..."
                            } else {
                                "Validate & Save"
                            };
                            if theme::primary_button(ui, btn_label, can_submit).clicked() {
                                submit = true;
                            }
                        });
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "Encrypted locally with Windows DPAPI. Never shared or logged.",
                            )
                            .color(p.text_secondary)
                            .size(11.0),
                        );
                    });

                    if submit && !is_validating {
                        self.start_validation(ui.ctx());
                    }
                }

                ui.add_space(8.0);

                // --- INSET GROUPED ACCOUNTS LIST (unified scrolling via outer ScrollArea) ---
                let target_ready = matches!(parsed_target, Some(Ok(_)));
                let mut launch_idx = None;
                let mut remove_id = None;
                let mut toggle_select_id = None;
                let mut toggle_pin_id = None;
                let streamer_mode = self.settings.streamer_mode;
                let selected_count = self.selected_ids.len();

                theme::card_frame(&p, Margin::ZERO).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    if self.accounts.is_empty() {
                        Frame::NONE
                            .inner_margin(Margin::symmetric(16, 16))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("No accounts saved yet")
                                        .color(p.text_primary)
                                        .size(13.5),
                                );
                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new(
                                        "Paste a .ROBLOSECURITY cookie above to add an account.",
                                    )
                                    .color(p.text_secondary)
                                    .size(11.5),
                                );
                            });
                    } else {
                        let count = self.accounts.len();
                        for (idx, account) in self.accounts.iter().enumerate() {
                            let is_this_launching =
                                self.launching_user_id == Some(account.user_id);
                            let is_confirming = self.confirm_remove_id == Some(account.user_id);
                            let mut is_selected = self.selected_ids.contains(&account.user_id);

                            let bg_slot = ui.painter().add(Shape::Noop);
                            let row_resp = Frame::NONE
                                .inner_margin(Margin::symmetric(14, 12))
                                .show(ui, |ui| {
                                    const ROW_HEIGHT: f32 = 40.0;
                                    let line1_h =
                                        ui.fonts_mut(|f| f.row_height(&FontId::proportional(14.0)));
                                    let line2_h =
                                        ui.fonts_mut(|f| f.row_height(&FontId::proportional(11.5)));
                                    // Optical +1.5px nudge compensates for font descender padding below baseline.
                                    let text_top_pad =
                                        ((ROW_HEIGHT - (line1_h + 2.0 + line2_h)) * 0.5 + 1.5)
                                            .max(0.0);

                                    ui.allocate_ui_with_layout(
                                        Vec2::new(ui.available_width(), ROW_HEIGHT),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.x = 12.0;

                                            let prev_selected = is_selected;
                                            theme::draw_checkbox(
                                                ui,
                                                &mut is_selected,
                                                !is_bulk_launching,
                                            );
                                            if is_selected != prev_selected {
                                                toggle_select_id = Some(account.user_id);
                                            }

                                            if streamer_mode {
                                                theme::draw_masked_avatar(ui, idx + 1);
                                            } else {
                                                theme::draw_avatar(
                                                    ui,
                                                    self.avatars.get(&account.user_id),
                                                    &account.display_name,
                                                );
                                            }

                                            let primary_name = if streamer_mode {
                                                format!("Account #{}", idx + 1)
                                            } else {
                                                account.display_name.clone()
                                            };
                                            let subtitle = if streamer_mode {
                                                "@•••••• · ID: ••••••".to_string()
                                            } else {
                                                format!(
                                                    "@{} · ID: {}",
                                                    account.username, account.user_id
                                                )
                                            };

                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 2.0;
                                                ui.add_space(text_top_pad);
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 7.0;
                                                    ui.label(
                                                        RichText::new(primary_name)
                                                            .color(p.text_primary)
                                                            .size(14.0),
                                                    );
                                                    theme::draw_presence(
                                                        ui,
                                                        self.presence
                                                            .get(&account.user_id)
                                                            .copied(),
                                                    );
                                                    match self
                                                        .session_states
                                                        .get(&account.user_id)
                                                        .copied()
                                                    {
                                                        Some(SessionState::Valid) => {
                                                            theme::draw_tiny_badge(
                                                                ui,
                                                                "Valid",
                                                                p.success,
                                                            );
                                                        }
                                                        Some(SessionState::Invalid) => {
                                                            theme::draw_tiny_badge(
                                                                ui,
                                                                "Invalid",
                                                                p.destructive,
                                                            );
                                                        }
                                                        Some(SessionState::Checking) => {
                                                            theme::draw_tiny_badge(
                                                                ui,
                                                                "Checking",
                                                                p.text_secondary,
                                                            );
                                                        }
                                                        Some(SessionState::Unknown) | None => {}
                                                    }
                                                    match self.moderation.get(&account.user_id) {
                                                        Some(ModerationStatus::AllGood) => {
                                                            theme::draw_tiny_badge(
                                                                ui,
                                                                "All good",
                                                                p.success,
                                                            );
                                                        }
                                                        Some(ModerationStatus::Warning {
                                                            reason,
                                                        }) => {
                                                            theme::draw_tiny_badge(
                                                                ui,
                                                                "Warning",
                                                                p.warning,
                                                            )
                                                            .on_hover_text(
                                                                reason.as_deref().unwrap_or(
                                                                    "Active Roblox warning on this account.",
                                                                ),
                                                            );
                                                        }
                                                        Some(ModerationStatus::Banned {
                                                            reason,
                                                        }) => {
                                                            theme::draw_tiny_badge(
                                                                ui,
                                                                "Banned",
                                                                p.destructive,
                                                            )
                                                            .on_hover_text(
                                                                reason.as_deref().unwrap_or(
                                                                    "Account is currently banned or suspended.",
                                                                ),
                                                            );
                                                        }
                                                        Some(ModerationStatus::TermsPending) => {
                                                            theme::draw_tiny_badge(
                                                                ui,
                                                                "Terms",
                                                                p.warning,
                                                            )
                                                            .on_hover_text(
                                                                "Pending terms agreement in browser",
                                                            );
                                                        }
                                                        Some(ModerationStatus::CheckRequired) => {
                                                            theme::draw_tiny_badge(
                                                                ui,
                                                                "Human check",
                                                                p.warning,
                                                            )
                                                            .on_hover_text(
                                                                "Unlock account in browser and refresh cookie",
                                                            );
                                                        }
                                                        Some(ModerationStatus::Unknown) | None => {}
                                                    }
                                                });
                                                ui.label(
                                                    RichText::new(subtitle)
                                                        .color(p.text_secondary)
                                                        .size(11.5),
                                                );
                                            });

                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing.x = 6.0;
                                                    let launch_label = if is_this_launching {
                                                        "Launching...".to_string()
                                                    } else if is_bulk_launching {
                                                        "Launch".to_string()
                                                    } else if let Some(rem) = cooldown_remaining {
                                                        format!("{}s", rem.as_secs() + 1)
                                                    } else {
                                                        "Launch".to_string()
                                                    };
                                                    let can_launch = !is_any_launching
                                                        && cooldown_remaining.is_none()
                                                        && target_ready;

                                                    if theme::primary_button(
                                                        ui,
                                                        &launch_label,
                                                        can_launch,
                                                    )
                                                    .clicked()
                                                    {
                                                        launch_idx = Some(idx);
                                                    }

                                                    if is_confirming {
                                                        if theme::ghost_neutral_button(
                                                            ui,
                                                            "Cancel",
                                                            Vec2::new(8.0, 5.0),
                                                        )
                                                        .clicked()
                                                        {
                                                            self.confirm_remove_id = None;
                                                        }
                                                        if theme::destructive_button(
                                                            ui,
                                                            "Confirm",
                                                            !is_any_launching,
                                                        )
                                                        .clicked()
                                                        {
                                                            remove_id = Some(account.user_id);
                                                        }
                                                    } else {
                                                        if theme::ghost_destructive_button(
                                                            ui,
                                                            "Remove",
                                                            !is_any_launching,
                                                        )
                                                        .clicked()
                                                        {
                                                            self.confirm_remove_id =
                                                                Some(account.user_id);
                                                        }
                                                        if theme::pin_button(
                                                            ui,
                                                            account.pinned,
                                                            !is_bulk_launching,
                                                        )
                                                        .on_hover_text(if account.pinned {
                                                            "Unpin account"
                                                        } else {
                                                            "Pin account to top"
                                                        })
                                                        .clicked()
                                                        {
                                                            toggle_pin_id = Some(account.user_id);
                                                        }
                                                    }
                                                },
                                            );
                                        },
                                    );
                                })
                                .response;

                            let row_hover_t = ui.ctx().animate_bool_with_time(
                                Id::unique(("acct_row_hover", account.user_id)),
                                ui.rect_contains_pointer(row_resp.rect),
                                0.14,
                            );
                            if row_hover_t > 0.01 {
                                let r = 10u8;
                                let row_rounding = match (idx == 0, idx + 1 == count) {
                                    (true, true) => CornerRadius::same(r),
                                    (true, false) => CornerRadius {
                                        nw: r,
                                        ne: r,
                                        sw: 0,
                                        se: 0,
                                    },
                                    (false, true) => CornerRadius {
                                        nw: 0,
                                        ne: 0,
                                        sw: r,
                                        se: r,
                                    },
                                    (false, false) => CornerRadius::ZERO,
                                };
                                ui.painter().set(
                                    bg_slot,
                                    Shape::rect_filled(
                                        row_resp.rect.shrink(1.0),
                                        row_rounding,
                                        theme::lerp_color(
                                            p.bg_surface,
                                            p.bg_surface_hover,
                                            row_hover_t,
                                        ),
                                    ),
                                );
                            }

                            if idx + 1 < count {
                                let (sep_rect, _) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 1.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().line_segment(
                                    [
                                        Pos2::new(sep_rect.left() + 14.0, sep_rect.center().y),
                                        Pos2::new(sep_rect.right() - 14.0, sep_rect.center().y),
                                    ],
                                    Stroke::new(1.0, p.hairline),
                                );
                            }
                        }
                    }
                });

                // Compact staggered bulk-launch action bar when 1+ accounts are selected.
                let mut start_bulk = false;
                let mut new_delay_secs: Option<u64> = None;
                if selected_count > 0 {
                    let delay_secs = storage::clamp_bulk_delay_secs(self.settings.bulk_delay_secs);
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(
                            RichText::new(format!("{selected_count} selected ·"))
                                .color(p.text_secondary)
                                .size(11.5),
                        );

                        if theme::stepper_button(
                            ui,
                            "−",
                            !is_bulk_launching && delay_secs > MIN_BULK_DELAY_SECS,
                        )
                        .on_hover_text("Decrease delay between launches (min 5s)")
                        .clicked()
                        {
                            new_delay_secs = Some(delay_secs.saturating_sub(1));
                        }

                        ui.label(
                            RichText::new(format!("{delay_secs}s"))
                                .color(p.text_primary)
                                .size(11.5),
                        );

                        if theme::stepper_button(
                            ui,
                            "+",
                            !is_bulk_launching && delay_secs < MAX_BULK_DELAY_SECS,
                        )
                        .on_hover_text("Increase delay between launches (max 20s)")
                        .clicked()
                        {
                            new_delay_secs = Some(delay_secs.saturating_add(1));
                        }

                        ui.label(
                            RichText::new("stagger")
                                .color(p.text_secondary)
                                .size(11.5),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let bulk_label = if is_bulk_launching {
                                "Bulk Launching...".to_string()
                            } else {
                                format!("Launch Selected ({selected_count})")
                            };
                            let can_bulk = target_ready
                                && !is_any_launching
                                && !is_rejoin_active
                                && cooldown_remaining.is_none();
                            if theme::primary_button(ui, &bulk_label, can_bulk).clicked() {
                                start_bulk = true;
                            }
                        });
                    });
                }

                if let Some(secs) = new_delay_secs {
                    self.update_bulk_delay_secs(secs);
                }

                if let Some(id) = toggle_pin_id {
                    self.toggle_pin(id);
                }

                if let Some(id) = toggle_select_id
                    && !self.selected_ids.remove(&id)
                {
                    self.selected_ids.insert(id);
                }

                if start_bulk {
                    self.start_bulk_launch(ui.ctx());
                }

                if let Some(idx) = launch_idx
                    && let Some(account) = self.accounts.get(idx).cloned()
                {
                    self.confirm_remove_id = None;
                    self.start_launch(ui.ctx(), &account);
                }

                if let Some(user_id) = remove_id {
                    self.remove_account(user_id);
                }
                        });
                    });
            });
    }
}

fn is_expired_cookie_error(err: &str) -> bool {
    roblox::is_session_or_challenge_error(err)
}

fn is_rate_limit_error(err: &str) -> bool {
    err.contains("429") || err.contains("rate-limited")
}

fn sanitize_history_note(err: &str) -> String {
    let collapsed = err.split_whitespace().collect::<Vec<_>>().join(" ");
    let truncated: String = collapsed.chars().take(120).collect();
    if truncated.is_empty() {
        "Launch failed.".to_string()
    } else {
        truncated
    }
}

fn select_top_servers(
    all: &[PublicServer],
    group_size: usize,
    mode: ServerFindMode,
) -> Vec<PublicServer> {
    let Some(best) = servers::select_server(all, group_size, mode) else {
        return Vec::new();
    };
    let mut list = vec![best];
    for srv in servers::filter_matching_servers(all, group_size, mode, 5) {
        if list.len() >= 5 {
            break;
        }
        if !list.iter().any(|existing| existing.id == srv.id) {
            list.push(srv);
        }
    }
    list
}

fn canonical_target_string(target: &LaunchTarget) -> String {
    if let Some(code) = &target.private_server_link_code {
        format!(
            "https://www.roblox.com/games/{}?privateServerLinkCode={code}",
            target.place_id
        )
    } else if let Some(job_id) = &target.game_instance_id {
        format!(
            "roblox://experiences/start?placeId={}&gameInstanceId={job_id}",
            target.place_id
        )
    } else {
        target.place_id.to_string()
    }
}

fn resolve_parsed_target(cookie: &str, parsed: ParsedTarget) -> Result<LaunchTarget, String> {
    match parsed {
        ParsedTarget::Direct(target) => Ok(target),
        ParsedTarget::ShareLink { code, link_type } => {
            roblox::resolve_share_link(cookie, &code, &link_type)
        }
    }
}

fn sleep_interruptible(duration: Duration, stop: &AtomicBool) -> bool {
    let start = Instant::now();
    while let Some(rem) = duration.checked_sub(start.elapsed()) {
        if stop.load(Ordering::Relaxed) {
            return true;
        }
        thread::sleep(REJOIN_SLEEP_TICK.min(rem));
    }
    stop.load(Ordering::Relaxed)
}

struct TrackedSessionSnapshot {
    account_id: u64,
    pid: u32,
    started_ms: Option<i64>,
    started_instant: Instant,
    log_path: Option<PathBuf>,
}

fn read_file_tail(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(max_bytes);
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let cap = len.saturating_sub(start).min(max_bytes) as usize;
    let mut buf = Vec::with_capacity(cap);
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn detect_disconnect_in_log_tail(tail: &str) -> Option<&'static str> {
    let mut detected: Option<&'static str> = None;
    for line in tail.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("connection accepted from") {
            detected = None;
            continue;
        }
        if lower.contains("connection lost") {
            detected = Some("Connection lost");
        } else if lower.contains("disconnected from the experience") {
            detected = Some("Disconnected from the experience");
        } else if lower.contains("lost connection with reason") {
            detected = Some("Lost connection with reason");
        } else if let Some(pos) = lower.find("error code:") {
            let after = lower[pos + "error code:".len()..].trim_start();
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            let is_zero = !digits.is_empty() && digits.chars().all(|c| c == '0');
            if !is_zero {
                detected = Some("Error Code");
            }
        }
    }
    detected
}

fn resolve_missing_session_logs(
    shared_sessions: &Arc<Mutex<SharedSessionState>>,
    logs_dir: &Path,
) {
    let tracked_procs: Vec<window_mgr::TrackedProcess> = {
        let Ok(mut state) = shared_sessions.lock() else {
            return;
        };
        let mut any_missing = false;
        let mut procs = Vec::new();
        for session in &mut state.sessions {
            let pid = session.child.id();
            let current_created_ms = window_mgr::process_created_ms(pid);
            if session.started_ms.is_none() {
                session.started_ms = current_created_ms;
            }
            if !window_mgr::same_process(session.started_ms, current_created_ms) {
                continue;
            }
            if let Some(started_ms) = session.started_ms {
                if session.log_path.is_none() {
                    any_missing = true;
                }
                procs.push(window_mgr::TrackedProcess { pid, started_ms });
            }
        }
        if !any_missing {
            return;
        }
        procs
    };

    if tracked_procs.is_empty() {
        return;
    }

    let matched = window_mgr::match_roblox_logs(logs_dir, &tracked_procs);
    if matched.is_empty() {
        return;
    }

    if let Ok(mut state) = shared_sessions.lock() {
        for session in &mut state.sessions {
            if session.log_path.is_some() {
                continue;
            }
            let pid = session.child.id();
            if let Some(path) = matched.get(&pid)
                && window_mgr::same_process(session.started_ms, window_mgr::process_created_ms(pid))
            {
                session.log_path = Some(path.clone());
            }
        }
    }
}

fn session_log_shows_disconnect(session: &TrackedSessionSnapshot) -> bool {
    if session.started_instant.elapsed() < REJOIN_LOG_GRACE_PERIOD {
        return false;
    }
    if !window_mgr::same_process(
        session.started_ms,
        window_mgr::process_created_ms(session.pid),
    ) {
        return false;
    }
    let Some(log_path) = session.log_path.as_deref() else {
        return false;
    };
    let Some(tail) = read_file_tail(log_path, LOG_TAIL_MAX_BYTES) else {
        return false;
    };
    detect_disconnect_in_log_tail(&tail).is_some()
}

fn poll_monitored_exits_in_worker(
    shared_sessions: &Arc<Mutex<SharedSessionState>>,
    monitored_ids: &HashSet<u64>,
) -> Vec<SessionRecord> {
    let mut exited_records = Vec::new();
    let Ok(mut guard) = shared_sessions.lock() else {
        return exited_records;
    };
    let state = &mut *guard;

    let mut remaining = Vec::with_capacity(state.sessions.len());
    for mut session in state.sessions.drain(..) {
        if monitored_ids.contains(&session.account_id) {
            match session.child.try_wait() {
                Ok(Some(status)) => {
                    state
                        .recently_exited
                        .insert(session.account_id, Instant::now());
                    let duration_secs = session.started_instant.elapsed().as_secs();
                    let ended_at = history::unix_secs_now();
                    let exit_code = status.code();
                    let outcome = history::classify_exit(exit_code);
                    exited_records.push(SessionRecord {
                        account_id: session.account_id,
                        username: session.username,
                        place_id: session.place_id,
                        started_at: session.started_at,
                        ended_at,
                        duration_secs,
                        exit_code,
                        outcome,
                        note: None,
                    });
                }
                Ok(None) => remaining.push(session),
                Err(_) => {}
            }
        } else {
            remaining.push(session);
        }
    }
    state.sessions = remaining;
    exited_records
}

fn terminate_account_sessions(
    shared_sessions: &Arc<Mutex<SharedSessionState>>,
    account_id: u64,
) -> (bool, Vec<SessionRecord>, Vec<SessionRecord>) {
    let mut extracted = Vec::new();
    if let Ok(mut state) = shared_sessions.lock() {
        state.recently_exited.remove(&account_id);
        let mut remaining = Vec::with_capacity(state.sessions.len());
        for session in state.sessions.drain(..) {
            if session.account_id == account_id {
                extracted.push(session);
            } else {
                remaining.push(session);
            }
        }
        state.sessions = remaining;
    }

    let mut killed_any = false;
    let mut replaced_records = Vec::new();
    let mut exited_records = Vec::new();

    for mut session in extracted {
        match session.child.try_wait() {
            Ok(Some(status)) => {
                let duration_secs = session.started_instant.elapsed().as_secs();
                let ended_at = history::unix_secs_now();
                let exit_code = status.code();
                let outcome = history::classify_exit(exit_code);
                exited_records.push(SessionRecord {
                    account_id: session.account_id,
                    username: session.username,
                    place_id: session.place_id,
                    started_at: session.started_at,
                    ended_at,
                    duration_secs,
                    exit_code,
                    outcome,
                    note: None,
                });
            }
            Ok(None) => {
                let pid = session.child.id();
                if !window_mgr::same_process(
                    session.started_ms,
                    window_mgr::process_created_ms(pid),
                ) {
                    continue;
                }
                let _ = session.child.kill();
                let _ = session.child.wait();
                killed_any = true;
                let duration_secs = session.started_instant.elapsed().as_secs();
                let ended_at = history::unix_secs_now();
                replaced_records.push(SessionRecord {
                    account_id: session.account_id,
                    username: session.username,
                    place_id: session.place_id,
                    started_at: session.started_at,
                    ended_at,
                    duration_secs,
                    exit_code: Some(0),
                    outcome: SessionOutcome::NormalExit,
                    note: Some("Replaced by Auto Rejoin".to_string()),
                });
            }
            Err(_) => {}
        }
    }

    (killed_any, replaced_records, exited_records)
}

#[allow(clippy::too_many_arguments)]
fn run_rejoin_worker(
    mut monitored: Vec<MonitoredAccount>,
    raw_input: String,
    parsed_target: ParsedTarget,
    client_selection: ClientSelection,
    custom_exe: Option<String>,
    resource_limits: ResourceLimits,
    stagger: Duration,
    mode: RejoinMode,
    interval_mins: u64,
    shared_sessions: Arc<Mutex<SharedSessionState>>,
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<RejoinEvent>,
    repaint_ctx: egui::Context,
) {
    let target = match parsed_target {
        ParsedTarget::Direct(t) => t,
        ParsedTarget::ShareLink { code, link_type } => {
            let _ = tx.send(RejoinEvent::ResolvingShareLink);
            repaint_ctx.request_repaint();

            let mut resolved = None;
            let mut last_err = "Failed to resolve share link.".to_string();
            let mut invalid_ids = Vec::new();
            let mut was_canceled = false;

            for acc in &monitored {
                if stop.load(Ordering::Relaxed) {
                    was_canceled = true;
                    break;
                }
                match roblox::resolve_share_link(&acc.cookie, &code, &link_type) {
                    Ok(t) => {
                        resolved = Some(t);
                        break;
                    }
                    Err(err) if is_expired_cookie_error(&err) => {
                        invalid_ids.push(acc.user_id);
                        last_err = err;
                        let _ = tx.send(RejoinEvent::AccountInvalid {
                            user_id: acc.user_id,
                            username: acc.username.clone(),
                        });
                        repaint_ctx.request_repaint();
                    }
                    Err(err) => {
                        last_err = err;
                        break;
                    }
                }
            }

            if !invalid_ids.is_empty() {
                monitored.retain(|a| !invalid_ids.contains(&a.user_id));
            }

            if was_canceled || stop.load(Ordering::Relaxed) {
                let _ = tx.send(RejoinEvent::ShareLinkResolved {
                    raw_input,
                    result: Err("Share link resolution canceled.".to_string()),
                });
                let _ = tx.send(RejoinEvent::Stopped {
                    reason: None,
                    error: false,
                });
                repaint_ctx.request_repaint();
                return;
            }

            match resolved {
                Some(t) => {
                    let _ = tx.send(RejoinEvent::ShareLinkResolved {
                        raw_input,
                        result: Ok(t.clone()),
                    });
                    repaint_ctx.request_repaint();
                    t
                }
                None => {
                    let _ = tx.send(RejoinEvent::ShareLinkResolved {
                        raw_input,
                        result: Err(last_err.clone()),
                    });
                    let _ = tx.send(RejoinEvent::Stopped {
                        reason: Some(format!("Auto Rejoin stopped: {last_err}")),
                        error: true,
                    });
                    repaint_ctx.request_repaint();
                    return;
                }
            }
        }
    };

    match mode {
        RejoinMode::OnDisconnect => {
            let rejoin_started_at = Instant::now();
            let mut last_presence_check = Instant::now();

            while !stop.load(Ordering::Relaxed) {
                if monitored.is_empty() {
                    let _ = tx.send(RejoinEvent::Stopped {
                        reason: Some(
                            "Auto Rejoin stopped: no valid monitored accounts remaining."
                                .to_string(),
                        ),
                        error: true,
                    });
                    repaint_ctx.request_repaint();
                    return;
                }

                if sleep_interruptible(REJOIN_LOCAL_CHECK_INTERVAL, &stop) {
                    let _ = tx.send(RejoinEvent::Stopped {
                        reason: None,
                        error: false,
                    });
                    repaint_ctx.request_repaint();
                    return;
                }

                let monitored_ids: HashSet<u64> = monitored.iter().map(|a| a.user_id).collect();
                for rec in poll_monitored_exits_in_worker(&shared_sessions, &monitored_ids) {
                    let _ = tx.send(RejoinEvent::SessionExited(rec));
                    repaint_ctx.request_repaint();
                }

                if let Some(logs_dir) = window_mgr::default_roblox_logs_dir() {
                    resolve_missing_session_logs(&shared_sessions, &logs_dir);
                }

                let (snapshots, recently_exited) = match shared_sessions.lock() {
                    Ok(state) => {
                        let snaps: Vec<TrackedSessionSnapshot> = state
                            .sessions
                            .iter()
                            .map(|s| TrackedSessionSnapshot {
                                account_id: s.account_id,
                                pid: s.child.id(),
                                started_ms: s.started_ms,
                                started_instant: s.started_instant,
                                log_path: s.log_path.clone(),
                            })
                            .collect();
                        (snaps, state.recently_exited.clone())
                    }
                    Err(_) => (Vec::new(), HashMap::new()),
                };

                let now = Instant::now();
                let mut due_indices = Vec::new();
                let mut due_set = HashSet::new();

                for (idx, acc) in monitored.iter().enumerate() {
                    let cooldown_ok = acc
                        .last_rejoin_at
                        .is_none_or(|t| now.duration_since(t) >= REJOIN_ACCOUNT_COOLDOWN);
                    if !cooldown_ok {
                        continue;
                    }

                    let exited_recently = recently_exited.get(&acc.user_id).is_some_and(|&exited_at| {
                        exited_at >= rejoin_started_at
                            && acc.last_rejoin_at.is_none_or(|last| exited_at > last)
                    });
                    let log_disconnected = snapshots
                        .iter()
                        .filter(|s| s.account_id == acc.user_id)
                        .any(session_log_shows_disconnect);

                    if exited_recently || log_disconnected {
                        due_indices.push(idx);
                        due_set.insert(idx);
                    }
                }

                if last_presence_check.elapsed() >= REJOIN_PRESENCE_POLL {
                    last_presence_check = Instant::now();
                    let ids: Vec<u64> = monitored.iter().map(|a| a.user_id).collect();
                    let mut presence_map = None;
                    let mut invalid_presence_ids = Vec::new();
                    for acc in &monitored {
                        match roblox::fetch_presence(&acc.cookie, &ids) {
                            Ok(map) => {
                                presence_map = Some(map);
                                break;
                            }
                            Err(err) if is_expired_cookie_error(&err) => {
                                invalid_presence_ids.push(acc.user_id);
                                let _ = tx.send(RejoinEvent::AccountInvalid {
                                    user_id: acc.user_id,
                                    username: acc.username.clone(),
                                });
                                repaint_ctx.request_repaint();
                            }
                            Err(_) => break,
                        }
                    }
                    if !invalid_presence_ids.is_empty() {
                        monitored.retain(|a| !invalid_presence_ids.contains(&a.user_id));
                        due_indices.clear();
                        due_set.clear();
                    }

                    if let Some(map) = presence_map {
                        let _ = tx.send(RejoinEvent::PresenceUpdate(map.clone()));
                        repaint_ctx.request_repaint();

                        let now = Instant::now();
                        for (idx, acc) in monitored.iter_mut().enumerate() {
                            if due_set.contains(&idx) {
                                continue;
                            }
                            if now < acc.grace_until {
                                acc.offline_streak = 0;
                                continue;
                            }

                            match map.get(&acc.user_id).copied() {
                                Some(PresenceStatus::InGame | PresenceStatus::Studio) => {
                                    acc.offline_streak = 0;
                                }
                                Some(PresenceStatus::Offline | PresenceStatus::Online) => {
                                    acc.offline_streak = acc.offline_streak.saturating_add(1);
                                    let cooldown_ok = acc.last_rejoin_at.is_none_or(|t| {
                                        now.duration_since(t) >= REJOIN_ACCOUNT_COOLDOWN
                                    });
                                    if acc.offline_streak >= 2 && cooldown_ok {
                                        due_indices.push(idx);
                                        due_set.insert(idx);
                                    }
                                }
                                Some(PresenceStatus::Unknown) | None => {}
                            }
                        }
                    }
                }

                if !due_indices.is_empty()
                    && relaunch_monitored_batch(
                        &mut monitored,
                        &due_indices,
                        &target,
                        &client_selection,
                        custom_exe.as_deref(),
                        &resource_limits,
                        &shared_sessions,
                        stagger,
                        &stop,
                        &tx,
                        &repaint_ctx,
                    )
                {
                    let _ = tx.send(RejoinEvent::Stopped {
                        reason: None,
                        error: false,
                    });
                    repaint_ctx.request_repaint();
                    return;
                }
            }
        }
        RejoinMode::Timer => {
            let interval = Duration::from_secs(interval_mins * 60);
            while !stop.load(Ordering::Relaxed) {
                if monitored.is_empty() {
                    let _ = tx.send(RejoinEvent::Stopped {
                        reason: Some(
                            "Auto Rejoin stopped: no valid monitored accounts remaining."
                                .to_string(),
                        ),
                        error: true,
                    });
                    repaint_ctx.request_repaint();
                    return;
                }

                let wait_start = Instant::now();
                let mut last_bucket = u64::MAX;
                while let Some(rem) = interval.checked_sub(wait_start.elapsed()) {
                    if stop.load(Ordering::Relaxed) {
                        let _ = tx.send(RejoinEvent::Stopped {
                            reason: None,
                            error: false,
                        });
                        repaint_ctx.request_repaint();
                        return;
                    }
                    let rem_secs = rem.as_secs();
                    let bucket = if rem_secs >= 60 {
                        rem_secs.div_ceil(60)
                    } else {
                        0
                    };
                    if bucket != last_bucket {
                        last_bucket = bucket;
                        let _ = tx.send(RejoinEvent::NextTimerTick {
                            remaining_secs: rem_secs,
                        });
                        repaint_ctx.request_repaint();
                    }
                    thread::sleep(REJOIN_SLEEP_TICK.min(rem));
                }

                let all_indices: Vec<usize> = (0..monitored.len()).collect();
                if relaunch_monitored_batch(
                    &mut monitored,
                    &all_indices,
                    &target,
                    &client_selection,
                    custom_exe.as_deref(),
                    &resource_limits,
                    &shared_sessions,
                    stagger,
                    &stop,
                    &tx,
                    &repaint_ctx,
                ) {
                    let _ = tx.send(RejoinEvent::Stopped {
                        reason: None,
                        error: false,
                    });
                    repaint_ctx.request_repaint();
                    return;
                }
            }
        }
    }

    let _ = tx.send(RejoinEvent::Stopped {
        reason: None,
        error: false,
    });
    repaint_ctx.request_repaint();
}

#[allow(clippy::too_many_arguments)]
fn relaunch_monitored_batch(
    monitored: &mut Vec<MonitoredAccount>,
    indices: &[usize],
    target: &LaunchTarget,
    client_selection: &ClientSelection,
    custom_exe: Option<&str>,
    resource_limits: &ResourceLimits,
    shared_sessions: &Arc<Mutex<SharedSessionState>>,
    stagger: Duration,
    stop: &AtomicBool,
    tx: &mpsc::Sender<RejoinEvent>,
    repaint_ctx: &egui::Context,
) -> bool {
    let mut invalid_ids = Vec::new();
    let total = indices.len();

    for (pos, &idx) in indices.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            return true;
        }
        let Some(acc) = monitored.get_mut(idx) else {
            continue;
        };

        let _ = tx.send(RejoinEvent::Relaunching {
            user_id: acc.user_id,
            username: acc.username.clone(),
        });
        repaint_ctx.request_repaint();

        let (killed_existing, replaced_records, exited_records) =
            terminate_account_sessions(shared_sessions, acc.user_id);
        for rec in replaced_records {
            let _ = tx.send(RejoinEvent::SessionReplaced(rec));
            repaint_ctx.request_repaint();
        }
        for rec in exited_records {
            let _ = tx.send(RejoinEvent::SessionExited(rec));
            repaint_ctx.request_repaint();
        }
        if killed_existing && sleep_interruptible(REJOIN_REPLACE_WAIT, stop) {
            return true;
        }

        match roblox::launch_account(
            &acc.cookie,
            &acc.browser_tracker_id,
            target,
            client_selection,
            custom_exe,
            resource_limits,
        ) {
            Ok(outcome) => {
                let now = Instant::now();
                acc.offline_streak = 0;
                acc.last_rejoin_at = Some(now);
                acc.grace_until = now + REJOIN_GRACE_PERIOD;
                if let Some(child) = outcome.child {
                    let started_ms = window_mgr::process_created_ms(child.id());
                    if let Ok(mut state) = shared_sessions.lock() {
                        state.recently_exited.remove(&acc.user_id);
                        state.sessions.push(ActiveSession {
                            account_id: acc.user_id,
                            username: acc.username.clone(),
                            place_id: target.place_id,
                            started_at: history::unix_secs_now(),
                            started_ms,
                            started_instant: now,
                            child,
                            seen_visible_window: false,
                            hidden_since: None,
                            log_path: None,
                        });
                    }
                }
                let _ = tx.send(RejoinEvent::Relaunched {
                    user_id: acc.user_id,
                    username: acc.username.clone(),
                    place_id: target.place_id,
                });
                repaint_ctx.request_repaint();
            }
            Err(err) if is_expired_cookie_error(&err) => {
                invalid_ids.push(acc.user_id);
                let _ = tx.send(RejoinEvent::AccountInvalid {
                    user_id: acc.user_id,
                    username: acc.username.clone(),
                });
                repaint_ctx.request_repaint();
            }
            Err(err) => {
                acc.last_rejoin_at = Some(Instant::now());
                let _ = tx.send(RejoinEvent::AccountError {
                    user_id: acc.user_id,
                    username: acc.username.clone(),
                    place_id: target.place_id,
                    error: err,
                });
                repaint_ctx.request_repaint();
            }
        }

        if pos + 1 < total && sleep_interruptible(stagger, stop) {
            return true;
        }
    }

    if !invalid_ids.is_empty() {
        monitored.retain(|a| !invalid_ids.contains(&a.user_id));
    }

    false
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{LOG_TAIL_MAX_BYTES, detect_disconnect_in_log_tail, read_file_tail};

    #[test]
    fn log_tail_detects_disconnect_markers() {
        let err_1025 = "\
2026-12-23T22:40:00.001Z,0.001,1000,6 [FLog::Output] RobloxPlayerBeta starting
2026-12-23T22:40:02.500Z,2.500,1000,6 [FLog::Network] Connection accepted from 128.116.1.1:50000
2026-12-23T22:45:10.000Z,310.0,1000,6 [FLog::Output] Disconnected (Error Code: 1025)";
        assert_eq!(detect_disconnect_in_log_tail(err_1025), Some("Error Code"));

        let conn_lost = "2026-12-23T22:45:10.000Z,310.0,1000,6 [FLog::Network] Connection lost";
        assert_eq!(
            detect_disconnect_in_log_tail(conn_lost),
            Some("Connection lost")
        );

        let exp_disc = "Prompt: Disconnected from the experience. Please try again.";
        assert_eq!(
            detect_disconnect_in_log_tail(exp_disc),
            Some("Disconnected from the experience")
        );

        let lost_reason = "[FLog::Network] Time[123]: Lost connection with reason : Timeout";
        assert_eq!(
            detect_disconnect_in_log_tail(lost_reason),
            Some("Lost connection with reason")
        );
    }

    #[test]
    fn log_tail_ignores_clean_startup_and_post_reconnect_lines() {
        let clean = "\
2026-12-23T22:40:00.001Z,0.001,1000,6 [FLog::Output] RobloxPlayerBeta starting
2026-12-23T22:40:01.000Z,1.000,1000,6 [FLog::Output] Init status Error Code: 0
2026-12-23T22:40:02.500Z,2.500,1000,6 [FLog::Network] Connection accepted from 128.116.1.1:50000
2026-12-23T22:40:05.000Z,5.000,1000,6 [FLog::Output] Signal:Disconnect() cleaned up";
        assert_eq!(detect_disconnect_in_log_tail(clean), None);

        let reconnected = "\
2026-12-23T22:42:00.000Z,120.0,1000,6 [FLog::Network] Lost connection with reason : Timeout
2026-12-23T22:42:15.000Z,135.0,1000,6 [FLog::Network] Connection accepted from 128.116.1.2:50001";
        assert_eq!(detect_disconnect_in_log_tail(reconnected), None);
    }

    #[test]
    fn read_tail_limits_window_and_detects_disconnects() -> Result<(), String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multiacc_log_test_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

        // Oversized log (> 32 KB): old disconnect before tail window is ignored when tail is clean.
        let mut big_log = String::from("2026-12-23T22:40:00.000Z,0.001,1000,6 Error Code: 1025\n");
        let filler = "2026-12-23T22:40:01.000Z,1.000,1000,6 [FLog::Output] Normal gameplay tick line\n";
        while big_log.len() < (LOG_TAIL_MAX_BYTES as usize) + 2048 {
            big_log.push_str(filler);
        }
        let log_a = dir.join("0.650_Player_AAA_last.log");
        fs::write(&log_a, &big_log).map_err(|e| e.to_string())?;

        let log_b = dir.join("0.650_Player_BBB_last.log");
        fs::write(
            &log_b,
            "2026-12-23T22:40:00.000Z,0.001,2000,6 [FLog::Output] Disconnected (Error Code: 1025)\n",
        )
        .map_err(|e| e.to_string())?;

        let tail_a = read_file_tail(&log_a, LOG_TAIL_MAX_BYTES)
            .ok_or_else(|| "Failed to read tail A".to_string())?;
        assert_eq!(detect_disconnect_in_log_tail(&tail_a), None);

        let tail_b = read_file_tail(&log_b, LOG_TAIL_MAX_BYTES)
            .ok_or_else(|| "Failed to read tail B".to_string())?;
        assert_eq!(detect_disconnect_in_log_tail(&tail_b), Some("Error Code"));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
