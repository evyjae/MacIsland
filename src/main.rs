#![allow(unexpected_cfgs)]

use std::ffi::{c_void, CStr};
use std::os::raw::c_char;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use cocoa::appkit::{
    NSApp,
    NSApplication,
    NSApplicationActivationPolicyAccessory,
    NSBackingStoreType,
    NSScreen,
    NSWindow,
    NSWindowStyleMask,
};

use cocoa::base::{id, nil, NO, YES};
use cocoa::foundation::{NSPoint, NSRect, NSSize, NSString};

use objc::{
    class,
    declare::ClassDecl,
    msg_send,
    runtime::{Object, Sel},
    sel,
    sel_impl,
};

// AppKit NSTextAlignment values on Intel x86_64 macOS
const ALIGN_LEFT: i64 = 0;
const ALIGN_RIGHT: i64 = 1;
const ALIGN_CENTER: i64 = 2;

// NSTrackingMouseEnteredAndExited (0x01) | NSTrackingActiveAlways (0x80) | NSTrackingInVisibleRect (0x200)
const TRACKING_OPTIONS: usize = 0x281;

const COLLAPSED_W: f64 = 236.0;
const COLLAPSED_H: f64 = 48.0;
const EXPANDED_W: f64 = 360.0;
const EXPANDED_H: f64 = 216.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MediaPlayer {
    None,
    Spotify,
    Music,
}

#[derive(Clone)]
struct MediaState {
    player: MediaPlayer,
    is_playing: bool,
    track: String,
    artist: String,
    position_secs: f64,
    duration_secs: f64,
    position_updated_at: Instant,
    artwork_key: String,
    artwork_bytes: Option<Vec<u8>>,
    artwork_version: u64,
}

impl Default for MediaState {
    fn default() -> Self {
        Self {
            player: MediaPlayer::None,
            is_playing: false,
            track: "No Media Playing".to_string(),
            artist: "Open Spotify or Apple Music".to_string(),
            position_secs: 0.0,
            duration_secs: 0.0,
            position_updated_at: Instant::now(),
            artwork_key: String::new(),
            artwork_bytes: None,
            artwork_version: 0,
        }
    }
}

#[derive(Clone)]
struct SystemState {
    battery_pct: Option<u8>,
    battery_charging: bool,
    volume_pct: u8,
    volume_muted: bool,
    volume_hud_until: Option<Instant>,
}

impl Default for SystemState {
    fn default() -> Self {
        Self {
            battery_pct: None,
            battery_charging: false,
            volume_pct: 50,
            volume_muted: false,
            volume_hud_until: None,
        }
    }
}

static MEDIA_STATE: OnceLock<Mutex<MediaState>> = OnceLock::new();
static SYSTEM_STATE: OnceLock<Mutex<SystemState>> = OnceLock::new();
static LOGGED_PERM_WARNING: AtomicBool = AtomicBool::new(false);

fn media_state() -> &'static Mutex<MediaState> {
    MEDIA_STATE.get_or_init(|| Mutex::new(MediaState::default()))
}

fn system_state() -> &'static Mutex<SystemState> {
    SYSTEM_STATE.get_or_init(|| Mutex::new(SystemState::default()))
}

static mut MAIN_WINDOW: id = nil;
static mut STATUS_ITEM: id = nil;
static mut EXPANDED: bool = false;
static mut ISLAND_VISIBLE: bool = true;
static mut HOVERING: bool = false;
static mut COLLAPSE_TIMER: id = nil;
static mut RENDERED_ARTWORK_VERSION: u64 = 0;
static mut ANIM_STEP: u64 = 0;

// Formatters
static mut COMPACT_TIME_FMT: id = nil;
static mut EXPANDED_TIME_FMT: id = nil;
static mut EXPANDED_DATE_FMT: id = nil;

// Collapsed pill views (Clock + Equalizer)
static mut COMPACT_DOT_LABEL: id = nil;
static mut COMPACT_TIME_LABEL: id = nil;
static mut EQ_BARS: [id; 4] = [nil; 4];

// Collapsed pill views (Volume HUD overlay)
static mut VOL_ICON_LABEL: id = nil;
static mut VOL_TRACK_VIEW: id = nil;
static mut VOL_FILL_VIEW: id = nil;
static mut VOL_PCT_LABEL: id = nil;

// Expanded pill views
static mut EXPANDED_TIME_LABEL: id = nil;
static mut EXPANDED_DATE_LABEL: id = nil;
static mut BATTERY_LABEL: id = nil;
static mut ARTWORK_VIEW: id = nil;
static mut ARTWORK_PLACEHOLDER_LABEL: id = nil;
static mut SOURCE_LABEL: id = nil;
static mut TRACK_LABEL: id = nil;
static mut ARTIST_LABEL: id = nil;
static mut ELAPSED_LABEL: id = nil;
static mut DURATION_LABEL: id = nil;
static mut PROG_TRACK_VIEW: id = nil;
static mut PROG_FILL_VIEW: id = nil;
static mut PREV_BTN: id = nil;
static mut PLAY_PAUSE_BTN: id = nil;
static mut NEXT_BTN: id = nil;

// Cached native button icons
static mut IMG_PREV: id = nil;
static mut IMG_PLAY: id = nil;
static mut IMG_PAUSE: id = nil;
static mut IMG_NEXT: id = nil;

// Cached colors
static mut COLOR_WHITE: id = nil;
static mut COLOR_SOFT_GRAY: id = nil;
static mut COLOR_DIM_GRAY: id = nil;
static mut COLOR_SPOTIFY_GREEN: id = nil;
static mut COLOR_APPLE_PINK: id = nil;
static mut COLOR_LOW_BATTERY: id = nil;

fn is_app_running(process_name: &str) -> bool {
    Command::new("pgrep")
        .args(["-x", process_name])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn run_osascript(script: &str) -> Option<String> {
    let output = Command::new("osascript").args(["-e", script]).output().ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        let err = String::from_utf8_lossy(&output.stderr);
        if err.contains("-1743") && !LOGGED_PERM_WARNING.swap(true, Ordering::Relaxed) {
            eprintln!(
                "[MacIsland] Automation permission blocked (-1743). \
                 Grant access in System Preferences > Security & Privacy > Privacy > Automation."
            );
        }
        None
    }
}

fn fetch_url_bytes(url: &str) -> Option<Vec<u8>> {
    if url.is_empty() {
        return None;
    }
    let output = Command::new("curl")
        .args(["-sL", "--max-time", "4", url])
        .output()
        .ok()?;
    if output.status.success() && !output.stdout.is_empty() {
        Some(output.stdout)
    } else {
        None
    }
}

fn extract_oembed_thumbnail(json: &str) -> Option<String> {
    let key = "\"thumbnail_url\":\"";
    let start = json.find(key)? + key.len();
    let rest = &json[start..];
    let end = rest.find('"')?;
    Some(rest[..end].replace("\\/", "/"))
}

fn fetch_spotify_artwork_async(track_id: String) {
    thread::spawn(move || {
        let clean_id = track_id
            .strip_prefix("spotify:track:")
            .unwrap_or(&track_id);
        if clean_id.is_empty() {
            return;
        }

        let oembed_url = format!(
            "https://open.spotify.com/oembed?url=https://open.spotify.com/track/{clean_id}"
        );
        let Some(json_bytes) = fetch_url_bytes(&oembed_url) else {
            return;
        };
        let json_str = String::from_utf8_lossy(&json_bytes);
        let Some(thumb_url) = extract_oembed_thumbnail(&json_str) else {
            return;
        };
        let Some(img_bytes) = fetch_url_bytes(&thumb_url) else {
            return;
        };

        if let Ok(mut guard) = media_state().lock() {
            if guard.artwork_key == track_id {
                guard.artwork_bytes = Some(img_bytes);
                guard.artwork_version = guard.artwork_version.wrapping_add(1);
            }
        }
    });
}

fn normalize_duration(raw: f64) -> f64 {
    if raw > 10_000.0 {
        raw / 1000.0
    } else {
        raw.max(0.0)
    }
}

fn format_mmss(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    let mins = total / 60;
    let rem = total % 60;
    format!("{mins}:{rem:02}")
}

fn query_spotify_applescript() -> Option<(MediaPlayer, bool, String, String, String, f64, f64)> {
    if !is_app_running("Spotify") {
        return None;
    }

    let script = r#"tell application "Spotify"
        set st to player state as string
        if st is "playing" or st is "paused" then
            set artUrl to ""
            try
                set artUrl to artwork url of current track as string
            end try
            set pos to player position as string
            set dur to duration of current track as string
            return st & "|||" & (name of current track as string) & "|||" & (artist of current track as string) & "|||" & artUrl & "|||" & pos & "|||" & dur
        else
            return "stopped|||"
        end if
    end tell"#;

    let result = run_osascript(script)?;
    let parts: Vec<&str> = result.split("|||").collect();
    if parts.len() >= 3 && (parts[0] == "playing" || parts[0] == "paused") {
        let track = if parts[1].is_empty() {
            "Unknown Track"
        } else {
            parts[1]
        };
        let artist = if parts[2].is_empty() {
            "Spotify"
        } else {
            parts[2]
        };
        let art_url = parts.get(3).copied().unwrap_or("").to_string();
        let pos = parts
            .get(4)
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);
        let dur = parts
            .get(5)
            .and_then(|s| s.parse::<f64>().ok())
            .map(normalize_duration)
            .unwrap_or(0.0);

        return Some((
            MediaPlayer::Spotify,
            parts[0] == "playing",
            track.to_string(),
            artist.to_string(),
            art_url,
            pos,
            dur,
        ));
    }

    None
}

fn query_music_applescript() -> Option<(MediaPlayer, bool, String, String, String, f64, f64)> {
    if !is_app_running("Music") {
        return None;
    }

    let script = r#"tell application "Music"
        set st to player state as string
        if st is "playing" or st is "paused" then
            set pos to player position as string
            set dur to duration of current track as string
            return st & "|||" & (name of current track as string) & "|||" & (artist of current track as string) & "|||" & pos & "|||" & dur
        else
            return "stopped|||"
        end if
    end tell"#;

    let result = run_osascript(script)?;
    let parts: Vec<&str> = result.split("|||").collect();
    if parts.len() >= 3 && (parts[0] == "playing" || parts[0] == "paused") {
        let track = if parts[1].is_empty() {
            "Unknown Track"
        } else {
            parts[1]
        };
        let artist = if parts[2].is_empty() {
            "Apple Music"
        } else {
            parts[2]
        };
        let pos = parts
            .get(3)
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);
        let dur = parts
            .get(4)
            .and_then(|s| s.parse::<f64>().ok())
            .map(normalize_duration)
            .unwrap_or(0.0);

        return Some((
            MediaPlayer::Music,
            parts[0] == "playing",
            track.to_string(),
            artist.to_string(),
            String::new(),
            pos,
            dur,
        ));
    }

    None
}

fn poll_media_once() {
    let spotify = query_spotify_applescript();
    let music = query_music_applescript();

    let picked = match (spotify, music) {
        (Some(s), _) if s.1 => Some(s),
        (_, Some(m)) if m.1 => Some(m),
        (Some(s), _) => Some(s),
        (_, Some(m)) => Some(m),
        (None, None) => None,
    };

    let Some((player, is_playing, track, artist, art_url, pos, dur)) = picked else {
        if !is_app_running("Spotify") && !is_app_running("Music") {
            if let Ok(mut guard) = media_state().lock() {
                if guard.player != MediaPlayer::None {
                    let next_ver = guard.artwork_version.wrapping_add(1);
                    *guard = MediaState {
                        artwork_version: next_ver,
                        ..MediaState::default()
                    };
                }
            }
        }
        return;
    };

    let (prev_key, prev_bytes, prev_ver) = media_state()
        .lock()
        .map(|g| (g.artwork_key.clone(), g.artwork_bytes.clone(), g.artwork_version))
        .unwrap_or_default();

    let (artwork_key, artwork_bytes, artwork_version) = if art_url.is_empty() {
        (prev_key, prev_bytes, prev_ver)
    } else if art_url == prev_key {
        (prev_key, prev_bytes, prev_ver)
    } else {
        (
            art_url.clone(),
            fetch_url_bytes(&art_url),
            prev_ver.wrapping_add(1),
        )
    };

    if let Ok(mut guard) = media_state().lock() {
        *guard = MediaState {
            player,
            is_playing,
            track,
            artist,
            position_secs: pos,
            duration_secs: dur,
            position_updated_at: Instant::now(),
            artwork_key,
            artwork_bytes,
            artwork_version,
        };
    }
}

fn poll_battery_once() {
    let Ok(output) = Command::new("pmset").args(["-g", "batt"]).output() else {
        return;
    };
    if !output.status.success() {
        return;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut pct: Option<u8> = None;
    for token in text.split_whitespace() {
        if let Some(num_str) = token.strip_suffix("%;") {
            if let Ok(val) = num_str.parse::<u8>() {
                pct = Some(val);
                break;
            }
        } else if let Some(num_str) = token.strip_suffix('%') {
            if let Ok(val) = num_str.parse::<u8>() {
                pct = Some(val);
                break;
            }
        }
    }

    let charging = text.contains("AC Power") && !text.contains("discharging");

    if let Ok(mut guard) = system_state().lock() {
        guard.battery_pct = pct;
        guard.battery_charging = charging;
    }
}

fn query_volume_once() -> Option<(u8, bool)> {
    let output = Command::new("osascript")
        .args([
            "-e",
            "set v to get volume settings",
            "-e",
            "return (output volume of v as string) & \"|\" & (output muted of v as string)",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.trim().split('|');
    let vol = parts.next()?.parse::<u8>().ok()?.min(100);
    let muted = parts.next()? == "true";
    Some((vol, muted))
}

fn send_media_command(action: &'static str) {
    thread::spawn(move || {
        let target_app = {
            let current = media_state()
                .lock()
                .map(|g| g.player)
                .unwrap_or(MediaPlayer::None);

            match current {
                MediaPlayer::Spotify => Some("Spotify"),
                MediaPlayer::Music => Some("Music"),
                MediaPlayer::None => {
                    if is_app_running("Spotify") {
                        Some("Spotify")
                    } else if is_app_running("Music") {
                        Some("Music")
                    } else {
                        None
                    }
                }
            }
        };

        if let Some(app_name) = target_app {
            let script = format!(r#"tell application "{app_name}" to {action}"#);
            let _ = run_osascript(&script);
            thread::sleep(Duration::from_millis(180));
            poll_media_once();
        }
    });
}

unsafe fn ns_string(text: &str) -> id {
    let s = NSString::alloc(nil).init_str(text);
    let _: id = msg_send![s, autorelease];
    s
}

unsafe fn ns_string_to_rust(obj: id) -> Option<String> {
    if obj == nil {
        return None;
    }
    let c_str: *const c_char = msg_send![obj, UTF8String];
    if c_str.is_null() {
        return None;
    }
    Some(CStr::from_ptr(c_str).to_string_lossy().into_owned())
}

unsafe fn dict_string(dict: id, key: &str) -> Option<String> {
    if dict == nil {
        return None;
    }
    let val: id = msg_send![dict, objectForKey: ns_string(key)];
    if val == nil {
        return None;
    }
    let desc: id = msg_send![val, description];
    ns_string_to_rust(desc)
}

unsafe fn dict_f64(dict: id, key: &str) -> Option<f64> {
    dict_string(dict, key)?.parse::<f64>().ok()
}

unsafe fn named_template_image(name: &str) -> id {
    let img: id = msg_send![class!(NSImage), imageNamed: ns_string(name)];
    if img != nil {
        let _: () = msg_send![img, setTemplate: YES];
        let _: id = msg_send![img, retain];
    }
    img
}

unsafe fn create_formatter(pattern: &str) -> id {
    let formatter: id = msg_send![class!(NSDateFormatter), alloc];
    let formatter: id = msg_send![formatter, init];
    let fmt = ns_string(pattern);
    let _: () = msg_send![formatter, setDateFormat: fmt];
    formatter
}

unsafe fn create_box_view(frame: NSRect, color: id, radius: f64, hidden: bool) -> id {
    let v: id = msg_send![class!(NSView), alloc];
    let v: id = msg_send![v, initWithFrame: frame];
    let _: () = msg_send![v, setWantsLayer: YES];
    let layer: id = msg_send![v, layer];
    let cg: id = msg_send![color, CGColor];
    let _: () = msg_send![layer, setBackgroundColor: cg];
    let _: () = msg_send![layer, setCornerRadius: radius];
    let _: () = msg_send![layer, setMasksToBounds: YES];
    let _: () = msg_send![v, setHidden: if hidden { YES } else { NO }];
    v
}

unsafe fn create_label(frame: NSRect, font: id, color: id, alignment: i64, hidden: bool) -> id {
    let label: id = msg_send![class!(NSTextField), alloc];
    let label: id = msg_send![label, initWithFrame: frame];

    let _: () = msg_send![label, setBezeled: NO];
    let _: () = msg_send![label, setDrawsBackground: NO];
    let _: () = msg_send![label, setEditable: NO];
    let _: () = msg_send![label, setSelectable: NO];
    let _: () = msg_send![label, setFont: font];
    let _: () = msg_send![label, setTextColor: color];
    let _: () = msg_send![label, setAlignment: alignment];
    let _: () = msg_send![label, setHidden: if hidden { YES } else { NO }];

    let cell: id = msg_send![label, cell];
    let _: () = msg_send![cell, setLineBreakMode: 4_u64];
    let _: () = msg_send![cell, setUsesSingleLineMode: YES];

    label
}

unsafe fn create_button(
    frame: NSRect,
    image: id,
    fallback_title: &str,
    font_size: f64,
    target: id,
    action: Sel,
) -> id {
    let btn: id = msg_send![class!(NSButton), alloc];
    let btn: id = msg_send![btn, initWithFrame: frame];

    let _: () = msg_send![btn, setBordered: NO];
    let _: () = msg_send![btn, setButtonType: 0_i64];

    if image != nil {
        let _: () = msg_send![btn, setImage: image];
        let _: () = msg_send![btn, setImagePosition: 1_u64];
        let _: () = msg_send![btn, setTitle: ns_string("")];
    } else {
        let _: () = msg_send![btn, setTitle: ns_string(fallback_title)];
        let font: id = msg_send![
            class!(NSFont),
            systemFontOfSize: font_size
            weight: 0.2_f64
        ];
        let _: () = msg_send![btn, setFont: font];
    }

    let _: () = msg_send![btn, setTarget: target];
    let _: () = msg_send![btn, setAction: action];
    let _: () = msg_send![btn, setHidden: YES];

    btn
}

unsafe fn handle_player_notification(player: MediaPlayer, notif: id) {
    let user_info: id = msg_send![notif, userInfo];
    if user_info == nil {
        return;
    }

    let state_str = dict_string(user_info, "Player State").unwrap_or_default();
    let lower = state_str.to_lowercase();

    if lower == "stopped" {
        if let Ok(mut guard) = media_state().lock() {
            let next_ver = guard.artwork_version.wrapping_add(1);
            *guard = MediaState {
                artwork_version: next_ver,
                ..MediaState::default()
            };
        }
        refresh_ui();
        return;
    }

    let is_playing = lower == "playing";
    let track = dict_string(user_info, "Name").unwrap_or_else(|| "Unknown Track".to_string());
    let default_artist = match player {
        MediaPlayer::Spotify => "Spotify",
        MediaPlayer::Music => "Apple Music",
        MediaPlayer::None => "",
    };
    let artist = dict_string(user_info, "Artist").unwrap_or_else(|| default_artist.to_string());
    let track_id = dict_string(user_info, "Track ID").unwrap_or_default();

    let raw_dur = dict_f64(user_info, "Duration")
        .or_else(|| dict_f64(user_info, "Total Time"))
        .unwrap_or(0.0);
    let duration_secs = normalize_duration(raw_dur);
    let position_secs = dict_f64(user_info, "Playback Position");

    let mut should_fetch_art = false;

    if let Ok(mut guard) = media_state().lock() {
        let same_track = guard.track == track && guard.artist == artist;
        guard.player = player;
        guard.is_playing = is_playing;
        guard.track = track;
        guard.artist = artist;

        if duration_secs > 0.0 {
            guard.duration_secs = duration_secs;
        }
        if let Some(pos) = position_secs {
            guard.position_secs = pos.max(0.0);
            guard.position_updated_at = Instant::now();
        } else if !same_track {
            guard.position_secs = 0.0;
            guard.position_updated_at = Instant::now();
        }

        if player == MediaPlayer::Spotify && !track_id.is_empty() && guard.artwork_key != track_id {
            guard.artwork_key = track_id.clone();
            guard.artwork_bytes = None;
            guard.artwork_version = guard.artwork_version.wrapping_add(1);
            should_fetch_art = true;
        }
    }

    if should_fetch_art {
        fetch_spotify_artwork_async(track_id);
    }

    refresh_ui();
}

extern "C" fn on_spotify_notification(_this: &Object, _cmd: Sel, notif: id) {
    unsafe {
        handle_player_notification(MediaPlayer::Spotify, notif);
    }
}

extern "C" fn on_music_notification(_this: &Object, _cmd: Sel, notif: id) {
    unsafe {
        handle_player_notification(MediaPlayer::Music, notif);
    }
}

unsafe fn cancel_collapse_timer() {
    if COLLAPSE_TIMER != nil {
        let _: () = msg_send![COLLAPSE_TIMER, invalidate];
        COLLAPSE_TIMER = nil;
    }
}

unsafe fn set_expanded_visibility(expanded: bool) {
    let hide_expanded = if expanded { NO } else { YES };

    if expanded {
        let _: () = msg_send![COMPACT_DOT_LABEL, setHidden: YES];
        let _: () = msg_send![COMPACT_TIME_LABEL, setHidden: YES];
        for bar in EQ_BARS {
            let _: () = msg_send![bar, setHidden: YES];
        }
        let _: () = msg_send![VOL_ICON_LABEL, setHidden: YES];
        let _: () = msg_send![VOL_TRACK_VIEW, setHidden: YES];
        let _: () = msg_send![VOL_FILL_VIEW, setHidden: YES];
        let _: () = msg_send![VOL_PCT_LABEL, setHidden: YES];
    }

    let _: () = msg_send![EXPANDED_TIME_LABEL, setHidden: hide_expanded];
    let _: () = msg_send![EXPANDED_DATE_LABEL, setHidden: hide_expanded];
    let _: () = msg_send![BATTERY_LABEL, setHidden: hide_expanded];
    let _: () = msg_send![ARTWORK_VIEW, setHidden: hide_expanded];
    let _: () = msg_send![SOURCE_LABEL, setHidden: hide_expanded];
    let _: () = msg_send![TRACK_LABEL, setHidden: hide_expanded];
    let _: () = msg_send![ARTIST_LABEL, setHidden: hide_expanded];
    let _: () = msg_send![ELAPSED_LABEL, setHidden: hide_expanded];
    let _: () = msg_send![DURATION_LABEL, setHidden: hide_expanded];
    let _: () = msg_send![PROG_TRACK_VIEW, setHidden: hide_expanded];
    let _: () = msg_send![PROG_FILL_VIEW, setHidden: hide_expanded];
    let _: () = msg_send![PREV_BTN, setHidden: hide_expanded];
    let _: () = msg_send![PLAY_PAUSE_BTN, setHidden: hide_expanded];
    let _: () = msg_send![NEXT_BTN, setHidden: hide_expanded];

    if !expanded {
        let _: () = msg_send![ARTWORK_PLACEHOLDER_LABEL, setHidden: YES];
    } else {
        let current_img: id = msg_send![ARTWORK_VIEW, image];
        let _: () = msg_send![
            ARTWORK_PLACEHOLDER_LABEL,
            setHidden: if current_img == nil { NO } else { YES }
        ];
    }
}

unsafe fn set_expanded(window: id, expand: bool) {
    if window == nil || EXPANDED == expand {
        return;
    }

    EXPANDED = expand;

    let screen = NSScreen::mainScreen(nil);
    let screen_frame = NSScreen::frame(screen);

    let (width, height, radius) = if expand {
        (EXPANDED_W, EXPANDED_H, 28.0_f64)
    } else {
        (COLLAPSED_W, COLLAPSED_H, 24.0_f64)
    };

    let x = screen_frame.origin.x + (screen_frame.size.width - width) / 2.0;
    let y = screen_frame.origin.y + screen_frame.size.height - 75.0 - height;
    let new_frame = NSRect::new(NSPoint::new(x, y), NSSize::new(width, height));

    let _: () = msg_send![
        window,
        setFrame: new_frame
        display: YES
        animate: YES
    ];

    let view: id = msg_send![window, contentView];
    let layer: id = msg_send![view, layer];
    let _: () = msg_send![layer, setCornerRadius: radius];

    set_expanded_visibility(expand);
    refresh_ui();
}

unsafe fn refresh_ui() {
    if COMPACT_TIME_LABEL == nil {
        return;
    }

    ANIM_STEP = ANIM_STEP.wrapping_add(1);

    // 1. Update clocks
    let now: id = msg_send![class!(NSDate), date];
    let compact_time: id = msg_send![COMPACT_TIME_FMT, stringFromDate: now];
    let expanded_time: id = msg_send![EXPANDED_TIME_FMT, stringFromDate: now];
    let expanded_date: id = msg_send![EXPANDED_DATE_FMT, stringFromDate: now];

    let _: () = msg_send![COMPACT_TIME_LABEL, setStringValue: compact_time];
    let _: () = msg_send![EXPANDED_TIME_LABEL, setStringValue: expanded_time];
    let _: () = msg_send![EXPANDED_DATE_LABEL, setStringValue: expanded_date];

    // 2. Read system status (battery & volume HUD)
    let mut show_vol_hud = false;
    let mut vol_pct: u8 = 0;
    let mut vol_muted = false;

    if let Ok(sys) = system_state().try_lock() {
        if let Some(pct) = sys.battery_pct {
            let bat_text = if sys.battery_charging {
                format!("⚡ {pct}%")
            } else {
                format!("{pct}%")
            };
            let bat_color = if sys.battery_charging {
                COLOR_SPOTIFY_GREEN
            } else if pct <= 20 {
                COLOR_LOW_BATTERY
            } else {
                COLOR_SOFT_GRAY
            };
            let _: () = msg_send![BATTERY_LABEL, setStringValue: ns_string(&bat_text)];
            let _: () = msg_send![BATTERY_LABEL, setTextColor: bat_color];
        } else {
            let _: () = msg_send![BATTERY_LABEL, setStringValue: ns_string("")];
        }

        if let Some(until) = sys.volume_hud_until {
            if Instant::now() < until {
                show_vol_hud = true;
                vol_pct = sys.volume_pct;
                vol_muted = sys.volume_muted;
            }
        }
    }

    // 3. Update media info, equalizer, progress bar & artwork
    let mut media_playing = false;
    let mut eq_color = COLOR_WHITE;

    if let Ok(guard) = media_state().try_lock() {
        media_playing = guard.is_playing;

        let (dot_str, dot_color, source_str, source_color) = match guard.player {
            MediaPlayer::Spotify => (
                "●",
                if guard.is_playing {
                    COLOR_SPOTIFY_GREEN
                } else {
                    COLOR_DIM_GRAY
                },
                if guard.is_playing {
                    "● Spotify • Playing"
                } else {
                    "● Spotify • Paused"
                },
                COLOR_SPOTIFY_GREEN,
            ),
            MediaPlayer::Music => (
                "●",
                if guard.is_playing {
                    COLOR_APPLE_PINK
                } else {
                    COLOR_DIM_GRAY
                },
                if guard.is_playing {
                    "● Apple Music • Playing"
                } else {
                    "● Apple Music • Paused"
                },
                COLOR_APPLE_PINK,
            ),
            MediaPlayer::None => ("", COLOR_DIM_GRAY, "No Media Active", COLOR_DIM_GRAY),
        };

        eq_color = source_color;

        let _: () = msg_send![COMPACT_DOT_LABEL, setStringValue: ns_string(dot_str)];
        let _: () = msg_send![COMPACT_DOT_LABEL, setTextColor: dot_color];

        let _: () = msg_send![SOURCE_LABEL, setStringValue: ns_string(source_str)];
        let _: () = msg_send![SOURCE_LABEL, setTextColor: source_color];
        let _: () = msg_send![TRACK_LABEL, setStringValue: ns_string(&guard.track)];
        let _: () = msg_send![ARTIST_LABEL, setStringValue: ns_string(&guard.artist)];

        if IMG_PLAY != nil && IMG_PAUSE != nil {
            let icon = if guard.is_playing { IMG_PAUSE } else { IMG_PLAY };
            let _: () = msg_send![PLAY_PAUSE_BTN, setImage: icon];
        } else {
            let play_icon = if guard.is_playing { "❚❚" } else { "▶" };
            let _: () = msg_send![PLAY_PAUSE_BTN, setTitle: ns_string(play_icon)];
        }

        // Interpolate live track progress
        let mut live_pos = guard.position_secs;
        if guard.is_playing {
            live_pos += guard.position_updated_at.elapsed().as_secs_f64();
        }
        if guard.duration_secs > 0.0 {
            live_pos = live_pos.min(guard.duration_secs);
            let pct = (live_pos / guard.duration_secs).clamp(0.0, 1.0);
            let fill_w = (224.0 * pct).max(4.0);
            let _: () = msg_send![
                PROG_FILL_VIEW,
                setFrame: NSRect::new(NSPoint::new(68.0, 72.0), NSSize::new(fill_w, 4.0))
            ];
            let _: () = msg_send![ELAPSED_LABEL, setStringValue: ns_string(&format_mmss(live_pos))];
            let _: () = msg_send![
                DURATION_LABEL,
                setStringValue: ns_string(&format_mmss(guard.duration_secs))
            ];
        } else {
            let _: () = msg_send![
                PROG_FILL_VIEW,
                setFrame: NSRect::new(NSPoint::new(68.0, 72.0), NSSize::new(0.0, 4.0))
            ];
            let _: () = msg_send![ELAPSED_LABEL, setStringValue: ns_string("0:00")];
            let _: () = msg_send![DURATION_LABEL, setStringValue: ns_string("0:00")];
        }

        // Update album artwork only when a new image version arrives.
        if guard.artwork_version != RENDERED_ARTWORK_VERSION {
            RENDERED_ARTWORK_VERSION = guard.artwork_version;

            if let Some(ref bytes) = guard.artwork_bytes {
                let ns_data: id = msg_send![
                    class!(NSData),
                    dataWithBytes: bytes.as_ptr() as *const c_void
                    length: bytes.len()
                ];
                let img: id = msg_send![class!(NSImage), alloc];
                let img: id = msg_send![img, initWithData: ns_data];
                if img != nil {
                    let _: () = msg_send![ARTWORK_VIEW, setImage: img];
                    let _: () = msg_send![img, release];
                    let _: () = msg_send![ARTWORK_PLACEHOLDER_LABEL, setHidden: YES];
                } else {
                    let _: () = msg_send![ARTWORK_VIEW, setImage: nil];
                    if EXPANDED {
                        let _: () = msg_send![ARTWORK_PLACEHOLDER_LABEL, setHidden: NO];
                    }
                }
            } else {
                let _: () = msg_send![ARTWORK_VIEW, setImage: nil];
                if EXPANDED {
                    let _: () = msg_send![ARTWORK_PLACEHOLDER_LABEL, setHidden: NO];
                }
            }
        }
    }

    // 4. Update Collapsed Pill Mode (Volume HUD vs Clock + Live Equalizer)
    if !EXPANDED {
        if show_vol_hud {
            let _: () = msg_send![COMPACT_DOT_LABEL, setHidden: YES];
            let _: () = msg_send![COMPACT_TIME_LABEL, setHidden: YES];
            for bar in EQ_BARS {
                let _: () = msg_send![bar, setHidden: YES];
            }

            let _: () = msg_send![VOL_ICON_LABEL, setHidden: NO];
            let _: () = msg_send![VOL_TRACK_VIEW, setHidden: NO];
            let _: () = msg_send![VOL_FILL_VIEW, setHidden: NO];
            let _: () = msg_send![VOL_PCT_LABEL, setHidden: NO];

            let icon_text = if vol_muted || vol_pct == 0 {
                "MUTE"
            } else {
                "VOL"
            };
            let pct_text = if vol_muted {
                "0%".to_string()
            } else {
                format!("{vol_pct}%")
            };
            let effective_pct = if vol_muted { 0.0 } else { (vol_pct as f64) / 100.0 };
            let fill_w = 114.0 * effective_pct;

            let _: () = msg_send![VOL_ICON_LABEL, setStringValue: ns_string(icon_text)];
            let _: () = msg_send![VOL_PCT_LABEL, setStringValue: ns_string(&pct_text)];
            let _: () = msg_send![
                VOL_FILL_VIEW,
                setFrame: NSRect::new(NSPoint::new(62.0, 21.0), NSSize::new(fill_w, 6.0))
            ];
        } else {
            let _: () = msg_send![VOL_ICON_LABEL, setHidden: YES];
            let _: () = msg_send![VOL_TRACK_VIEW, setHidden: YES];
            let _: () = msg_send![VOL_FILL_VIEW, setHidden: YES];
            let _: () = msg_send![VOL_PCT_LABEL, setHidden: YES];

            let _: () = msg_send![COMPACT_DOT_LABEL, setHidden: NO];
            let _: () = msg_send![COMPACT_TIME_LABEL, setHidden: NO];

            let eq_cg: id = msg_send![eq_color, CGColor];
            let t = (ANIM_STEP as f64) * 0.55;
            let phases = [0.0_f64, 1.4, 2.7, 4.1];
            let freqs = [1.0_f64, 1.35, 0.85, 1.55];

            for i in 0..4 {
                let bar = EQ_BARS[i];
                if media_playing {
                    let _: () = msg_send![bar, setHidden: NO];
                    let wave = ((t * freqs[i] + phases[i]).sin() + 1.0) * 0.5;
                    let h = 4.0 + wave * 14.0;
                    let x = 194.0 + (i as f64) * 6.0;
                    let y = 24.0 - h / 2.0;
                    let _: () = msg_send![
                        bar,
                        setFrame: NSRect::new(NSPoint::new(x, y), NSSize::new(3.5, h))
                    ];
                    let layer: id = msg_send![bar, layer];
                    let _: () = msg_send![layer, setBackgroundColor: eq_cg];
                } else {
                    let _: () = msg_send![bar, setHidden: YES];
                }
            }
        }
    }
}

extern "C" fn update_tick(_this: &Object, _cmd: Sel, _timer: id) {
    unsafe {
        refresh_ui();
    }
}

extern "C" fn mouse_entered(_this: &Object, _cmd: Sel, _event: id) {
    unsafe {
        HOVERING = true;
        cancel_collapse_timer();
        if !EXPANDED {
            set_expanded(MAIN_WINDOW, true);
        }
    }
}

extern "C" fn mouse_exited(this: &Object, _cmd: Sel, _event: id) {
    unsafe {
        HOVERING = false;
        cancel_collapse_timer();

        let view_ptr = this as *const Object as id;
        COLLAPSE_TIMER = msg_send![
            class!(NSTimer),
            scheduledTimerWithTimeInterval: 0.35_f64
            target: view_ptr
            selector: sel!(collapseIfNotHovering:)
            userInfo: nil
            repeats: NO
        ];
    }
}

extern "C" fn collapse_if_not_hovering(_this: &Object, _cmd: Sel, _timer: id) {
    unsafe {
        COLLAPSE_TIMER = nil;
        if !HOVERING && EXPANDED {
            set_expanded(MAIN_WINDOW, false);
        }
    }
}

extern "C" fn mouse_down(_this: &Object, _cmd: Sel, _event: id) {
    unsafe {
        cancel_collapse_timer();
        set_expanded(MAIN_WINDOW, !EXPANDED);
    }
}

extern "C" fn on_prev(_this: &Object, _cmd: Sel, _sender: id) {
    send_media_command("previous track");
}

extern "C" fn on_play_pause(_this: &Object, _cmd: Sel, _sender: id) {
    send_media_command("playpause");
}

extern "C" fn on_next(_this: &Object, _cmd: Sel, _sender: id) {
    send_media_command("next track");
}

extern "C" fn on_toggle_island(_this: &Object, _cmd: Sel, _sender: id) {
    unsafe {
        cancel_collapse_timer();
        if !ISLAND_VISIBLE {
            ISLAND_VISIBLE = true;
            MAIN_WINDOW.orderFrontRegardless();
        }
        set_expanded(MAIN_WINDOW, !EXPANDED);
    }
}

extern "C" fn on_toggle_visibility(_this: &Object, _cmd: Sel, _sender: id) {
    unsafe {
        cancel_collapse_timer();
        if ISLAND_VISIBLE {
            ISLAND_VISIBLE = false;
            let _: () = msg_send![MAIN_WINDOW, orderOut: nil];
        } else {
            ISLAND_VISIBLE = true;
            MAIN_WINDOW.orderFrontRegardless();
        }
    }
}

extern "C" fn on_quit(_this: &Object, _cmd: Sel, _sender: id) {
    unsafe {
        let app = NSApp();
        let _: () = msg_send![app, terminate: nil];
    }
}

unsafe fn setup_menu_bar(target: id) {
    let status_bar: id = msg_send![class!(NSStatusBar), systemStatusBar];
    let status_item: id = msg_send![status_bar, statusItemWithLength: -1.0_f64];
    let _: id = msg_send![status_item, retain];
    STATUS_ITEM = status_item;

    let status_btn: id = msg_send![status_item, button];
    let _: () = msg_send![status_btn, setTitle: ns_string("◉")];

    let menu: id = msg_send![class!(NSMenu), alloc];
    let menu: id = msg_send![menu, initWithTitle: ns_string("MacIsland")];

    let add_item = |title: &str, action: Sel, key: &str| {
        let item: id = msg_send![class!(NSMenuItem), alloc];
        let item: id = msg_send![
            item,
            initWithTitle: ns_string(title)
            action: action
            keyEquivalent: ns_string(key)
        ];
        let _: () = msg_send![item, setTarget: target];
        let _: () = msg_send![menu, addItem: item];
    };

    add_item("Toggle Expand", sel!(onToggleIsland:), "e");
    add_item("Show / Hide Island", sel!(onToggleVisibility:), "h");

    let sep: id = msg_send![class!(NSMenuItem), separatorItem];
    let _: () = msg_send![menu, addItem: sep];

    add_item("Quit MacIsland", sel!(onQuit:), "q");

    let _: () = msg_send![status_item, setMenu: menu];
}

fn main() {
    // Thread 1: Media AppleScript fallback poll (syncs position/duration and initial track)
    thread::spawn(|| loop {
        poll_media_once();
        thread::sleep(Duration::from_millis(2500));
    });

    // Thread 2: Battery percentage & charging state poll
    thread::spawn(|| loop {
        poll_battery_once();
        thread::sleep(Duration::from_secs(15));
    });

    // Thread 3: Volume change watcher for Dynamic Island Volume HUD
    thread::spawn(|| {
        let mut last_vol: Option<(u8, bool)> = query_volume_once();
        if let Some((v, m)) = last_vol {
            if let Ok(mut guard) = system_state().lock() {
                guard.volume_pct = v;
                guard.volume_muted = m;
            }
        }
        loop {
            thread::sleep(Duration::from_millis(350));
            if let Some(current) = query_volume_once() {
                if last_vol != Some(current) {
                    last_vol = Some(current);
                    if let Ok(mut guard) = system_state().lock() {
                        guard.volume_pct = current.0;
                        guard.volume_muted = current.1;
                        guard.volume_hud_until = Some(Instant::now() + Duration::from_millis(1800));
                    }
                }
            }
        }
    });

    unsafe {
        let app = NSApp();
        app.setActivationPolicy_(NSApplicationActivationPolicyAccessory);

        let screen = NSScreen::mainScreen(nil);
        let frame = NSScreen::frame(screen);

        let x = frame.origin.x + (frame.size.width - COLLAPSED_W) / 2.0;
        let y = frame.origin.y + frame.size.height - 75.0 - COLLAPSED_H;
        let rect = NSRect::new(NSPoint::new(x, y), NSSize::new(COLLAPSED_W, COLLAPSED_H));

        let window = NSWindow::alloc(nil).initWithContentRect_styleMask_backing_defer_(
            rect,
            NSWindowStyleMask::NSBorderlessWindowMask,
            NSBackingStoreType::NSBackingStoreBuffered,
            NO,
        );
        MAIN_WINDOW = window;

        window.setOpaque_(NO);
        window.setHasShadow_(YES);

        let clear_color: id = msg_send![class!(NSColor), clearColor];
        window.setBackgroundColor_(clear_color);

        let dark_appearance: id = msg_send![
            class!(NSAppearance),
            appearanceNamed: ns_string("NSAppearanceNameDarkAqua")
        ];
        if dark_appearance != nil {
            let _: () = msg_send![window, setAppearance: dark_appearance];
        }

        let _: () = msg_send![window, setLevel: 25_i64];
        let _: () = msg_send![window, setHidesOnDeactivate: NO];
        let _: () = msg_send![window, setCollectionBehavior: 17_i64];

        let mut view_class =
            ClassDecl::new("MacIslandView", class!(NSView)).expect("Could not create MacIslandView");

        view_class.add_method(
            sel!(mouseDown:),
            mouse_down as extern "C" fn(&Object, Sel, id),
        );
        view_class.add_method(
            sel!(mouseEntered:),
            mouse_entered as extern "C" fn(&Object, Sel, id),
        );
        view_class.add_method(
            sel!(mouseExited:),
            mouse_exited as extern "C" fn(&Object, Sel, id),
        );
        view_class.add_method(
            sel!(collapseIfNotHovering:),
            collapse_if_not_hovering as extern "C" fn(&Object, Sel, id),
        );
        view_class.add_method(
            sel!(updateTick:),
            update_tick as extern "C" fn(&Object, Sel, id),
        );
        view_class.add_method(
            sel!(onSpotifyNotification:),
            on_spotify_notification as extern "C" fn(&Object, Sel, id),
        );
        view_class.add_method(
            sel!(onMusicNotification:),
            on_music_notification as extern "C" fn(&Object, Sel, id),
        );
        view_class.add_method(sel!(onPrev:), on_prev as extern "C" fn(&Object, Sel, id));
        view_class.add_method(
            sel!(onPlayPause:),
            on_play_pause as extern "C" fn(&Object, Sel, id),
        );
        view_class.add_method(sel!(onNext:), on_next as extern "C" fn(&Object, Sel, id));
        view_class.add_method(
            sel!(onToggleIsland:),
            on_toggle_island as extern "C" fn(&Object, Sel, id),
        );
        view_class.add_method(
            sel!(onToggleVisibility:),
            on_toggle_visibility as extern "C" fn(&Object, Sel, id),
        );
        view_class.add_method(sel!(onQuit:), on_quit as extern "C" fn(&Object, Sel, id));

        let view_class = view_class.register();

        let view: id = msg_send![view_class, alloc];
        let view: id = msg_send![
            view,
            initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(COLLAPSED_W, COLLAPSED_H))
        ];

        // Subscribe to zero-permission macOS distributed playback notifications.
        let dnc: id = msg_send![class!(NSDistributedNotificationCenter), defaultCenter];
        let _: () = msg_send![
            dnc,
            addObserver: view
            selector: sel!(onSpotifyNotification:)
            name: ns_string("com.spotify.client.PlaybackStateChanged")
            object: nil
        ];
        let _: () = msg_send![
            dnc,
            addObserver: view
            selector: sel!(onMusicNotification:)
            name: ns_string("com.apple.Music.playerInfo")
            object: nil
        ];

        // Configure the black pill layer.
        let _: () = msg_send![view, setWantsLayer: YES];
        let layer: id = msg_send![view, layer];
        let black: id = msg_send![class!(NSColor), blackColor];
        let black_cg: id = msg_send![black, CGColor];

        let _: () = msg_send![layer, setBackgroundColor: black_cg];
        let _: () = msg_send![layer, setCornerRadius: 24.0_f64];
        let _: () = msg_send![layer, setMasksToBounds: YES];

        // Add hover tracking area.
        let tracking_area: id = msg_send![class!(NSTrackingArea), alloc];
        let tracking_area: id = msg_send![
            tracking_area,
            initWithRect: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0))
            options: TRACKING_OPTIONS
            owner: view
            userInfo: nil
        ];
        let _: () = msg_send![view, addTrackingArea: tracking_area];

        // Load native monochrome template icons.
        IMG_PREV = named_template_image("NSTouchBarSkipBackTemplate");
        IMG_PLAY = named_template_image("NSTouchBarPlayTemplate");
        IMG_PAUSE = named_template_image("NSTouchBarPauseTemplate");
        IMG_NEXT = named_template_image("NSTouchBarSkipAheadTemplate");

        // Cache colors.
        COLOR_WHITE = msg_send![class!(NSColor), whiteColor];
        COLOR_SOFT_GRAY =
            msg_send![class!(NSColor), colorWithCalibratedWhite: 0.72_f64 alpha: 1.0_f64];
        COLOR_DIM_GRAY =
            msg_send![class!(NSColor), colorWithCalibratedWhite: 0.35_f64 alpha: 1.0_f64];
        COLOR_SPOTIFY_GREEN = msg_send![
            class!(NSColor),
            colorWithSRGBRed: 0.114_f64
            green: 0.725_f64
            blue: 0.329_f64
            alpha: 1.0_f64
        ];
        COLOR_APPLE_PINK = msg_send![
            class!(NSColor),
            colorWithSRGBRed: 0.980_f64
            green: 0.176_f64
            blue: 0.282_f64
            alpha: 1.0_f64
        ];
        COLOR_LOW_BATTERY = msg_send![
            class!(NSColor),
            colorWithSRGBRed: 1.0_f64
            green: 0.34_f64
            blue: 0.28_f64
            alpha: 1.0_f64
        ];

        // Prepare date/time formatters.
        COMPACT_TIME_FMT = create_formatter("h:mm a");
        EXPANDED_TIME_FMT = create_formatter("h:mm:ss a");
        EXPANDED_DATE_FMT = create_formatter("EEE, MMM d");

        // --- Collapsed Pill UI (236x48) ---
        let compact_time_font: id = msg_send![
            class!(NSFont),
            monospacedDigitSystemFontOfSize: 15.0_f64
            weight: 0.25_f64
        ];
        let icon_font: id = msg_send![class!(NSFont), systemFontOfSize: 12.0_f64 weight: 0.3_f64];
        let hud_font: id = msg_send![
            class!(NSFont),
            monospacedDigitSystemFontOfSize: 11.0_f64
            weight: 0.35_f64
        ];

        COMPACT_DOT_LABEL = create_label(
            NSRect::new(NSPoint::new(16.0, 13.0), NSSize::new(18.0, 22.0)),
            icon_font,
            COLOR_DIM_GRAY,
            ALIGN_LEFT,
            false,
        );
        COMPACT_TIME_LABEL = create_label(
            NSRect::new(NSPoint::new(38.0, 12.0), NSSize::new(148.0, 24.0)),
            compact_time_font,
            COLOR_WHITE,
            ALIGN_CENTER,
            false,
        );

        for i in 0..4 {
            let x = 194.0 + (i as f64) * 6.0;
            EQ_BARS[i] = create_box_view(
                NSRect::new(NSPoint::new(x, 20.0), NSSize::new(3.5, 8.0)),
                COLOR_SPOTIFY_GREEN,
                1.75,
                true,
            );
        }

        // Volume HUD overlay (shown in collapsed pill when volume changes)
        VOL_ICON_LABEL = create_label(
            NSRect::new(NSPoint::new(16.0, 15.0), NSSize::new(40.0, 18.0)),
            hud_font,
            COLOR_SOFT_GRAY,
            ALIGN_LEFT,
            true,
        );
        VOL_TRACK_VIEW = create_box_view(
            NSRect::new(NSPoint::new(62.0, 21.0), NSSize::new(114.0, 6.0)),
            COLOR_DIM_GRAY,
            3.0,
            true,
        );
        VOL_FILL_VIEW = create_box_view(
            NSRect::new(NSPoint::new(62.0, 21.0), NSSize::new(57.0, 6.0)),
            COLOR_WHITE,
            3.0,
            true,
        );
        VOL_PCT_LABEL = create_label(
            NSRect::new(NSPoint::new(182.0, 15.0), NSSize::new(38.0, 18.0)),
            hud_font,
            COLOR_WHITE,
            ALIGN_RIGHT,
            true,
        );

        // --- Expanded Pill UI (360x216) ---
        let exp_time_font: id = msg_send![
            class!(NSFont),
            monospacedDigitSystemFontOfSize: 13.0_f64
            weight: 0.25_f64
        ];
        let exp_date_font: id =
            msg_send![class!(NSFont), systemFontOfSize: 12.5_f64 weight: 0.0_f64];
        let bat_font: id = msg_send![
            class!(NSFont),
            monospacedDigitSystemFontOfSize: 12.0_f64
            weight: 0.25_f64
        ];
        let source_font: id = msg_send![class!(NSFont), systemFontOfSize: 11.0_f64 weight: 0.3_f64];
        let track_font: id = msg_send![class!(NSFont), systemFontOfSize: 16.0_f64 weight: 0.4_f64];
        let artist_font: id = msg_send![class!(NSFont), systemFontOfSize: 13.0_f64 weight: 0.0_f64];
        let prog_time_font: id = msg_send![
            class!(NSFont),
            monospacedDigitSystemFontOfSize: 10.5_f64
            weight: 0.1_f64
        ];
        let art_placeholder_font: id =
            msg_send![class!(NSFont), systemFontOfSize: 26.0_f64 weight: 0.1_f64];

        EXPANDED_TIME_LABEL = create_label(
            NSRect::new(NSPoint::new(20.0, 180.0), NSSize::new(110.0, 20.0)),
            exp_time_font,
            COLOR_WHITE,
            ALIGN_LEFT,
            true,
        );
        EXPANDED_DATE_LABEL = create_label(
            NSRect::new(NSPoint::new(125.0, 180.0), NSSize::new(120.0, 20.0)),
            exp_date_font,
            COLOR_SOFT_GRAY,
            ALIGN_CENTER,
            true,
        );
        BATTERY_LABEL = create_label(
            NSRect::new(NSPoint::new(250.0, 180.0), NSSize::new(90.0, 20.0)),
            bat_font,
            COLOR_SOFT_GRAY,
            ALIGN_RIGHT,
            true,
        );

        // Rounded album artwork view (62x62)
        let artwork_frame = NSRect::new(NSPoint::new(20.0, 100.0), NSSize::new(62.0, 62.0));
        let art_view: id = msg_send![class!(NSImageView), alloc];
        let art_view: id = msg_send![art_view, initWithFrame: artwork_frame];
        let _: () = msg_send![art_view, setImageScaling: 3_u64];
        let _: () = msg_send![art_view, setWantsLayer: YES];
        let art_layer: id = msg_send![art_view, layer];
        let card_bg: id =
            msg_send![class!(NSColor), colorWithCalibratedWhite: 0.14_f64 alpha: 1.0_f64];
        let card_bg_cg: id = msg_send![card_bg, CGColor];
        let _: () = msg_send![art_layer, setBackgroundColor: card_bg_cg];
        let _: () = msg_send![art_layer, setCornerRadius: 12.0_f64];
        let _: () = msg_send![art_layer, setMasksToBounds: YES];
        let _: () = msg_send![art_view, setHidden: YES];
        ARTWORK_VIEW = art_view;

        ARTWORK_PLACEHOLDER_LABEL = create_label(
            NSRect::new(NSPoint::new(20.0, 113.0), NSSize::new(62.0, 34.0)),
            art_placeholder_font,
            COLOR_DIM_GRAY,
            ALIGN_CENTER,
            true,
        );
        let _: () = msg_send![ARTWORK_PLACEHOLDER_LABEL, setStringValue: ns_string("♪")];

        SOURCE_LABEL = create_label(
            NSRect::new(NSPoint::new(94.0, 146.0), NSSize::new(246.0, 16.0)),
            source_font,
            COLOR_DIM_GRAY,
            ALIGN_LEFT,
            true,
        );
        TRACK_LABEL = create_label(
            NSRect::new(NSPoint::new(94.0, 120.0), NSSize::new(246.0, 24.0)),
            track_font,
            COLOR_WHITE,
            ALIGN_LEFT,
            true,
        );
        ARTIST_LABEL = create_label(
            NSRect::new(NSPoint::new(94.0, 100.0), NSSize::new(246.0, 18.0)),
            artist_font,
            COLOR_SOFT_GRAY,
            ALIGN_LEFT,
            true,
        );

        // Live track progress bar row
        ELAPSED_LABEL = create_label(
            NSRect::new(NSPoint::new(20.0, 66.0), NSSize::new(42.0, 16.0)),
            prog_time_font,
            COLOR_SOFT_GRAY,
            ALIGN_LEFT,
            true,
        );
        PROG_TRACK_VIEW = create_box_view(
            NSRect::new(NSPoint::new(68.0, 72.0), NSSize::new(224.0, 4.0)),
            COLOR_DIM_GRAY,
            2.0,
            true,
        );
        PROG_FILL_VIEW = create_box_view(
            NSRect::new(NSPoint::new(68.0, 72.0), NSSize::new(0.0, 4.0)),
            COLOR_WHITE,
            2.0,
            true,
        );
        DURATION_LABEL = create_label(
            NSRect::new(NSPoint::new(298.0, 66.0), NSSize::new(42.0, 16.0)),
            prog_time_font,
            COLOR_SOFT_GRAY,
            ALIGN_RIGHT,
            true,
        );

        PREV_BTN = create_button(
            NSRect::new(NSPoint::new(96.0, 14.0), NSSize::new(48.0, 42.0)),
            IMG_PREV,
            "◄◄",
            16.0,
            view,
            sel!(onPrev:),
        );
        PLAY_PAUSE_BTN = create_button(
            NSRect::new(NSPoint::new(156.0, 14.0), NSSize::new(48.0, 42.0)),
            IMG_PLAY,
            "▶",
            20.0,
            view,
            sel!(onPlayPause:),
        );
        NEXT_BTN = create_button(
            NSRect::new(NSPoint::new(216.0, 14.0), NSSize::new(48.0, 42.0)),
            IMG_NEXT,
            "►►",
            16.0,
            view,
            sel!(onNext:),
        );

        for subview in [
            COMPACT_DOT_LABEL,
            COMPACT_TIME_LABEL,
            EQ_BARS[0],
            EQ_BARS[1],
            EQ_BARS[2],
            EQ_BARS[3],
            VOL_ICON_LABEL,
            VOL_TRACK_VIEW,
            VOL_FILL_VIEW,
            VOL_PCT_LABEL,
            EXPANDED_TIME_LABEL,
            EXPANDED_DATE_LABEL,
            BATTERY_LABEL,
            ARTWORK_VIEW,
            ARTWORK_PLACEHOLDER_LABEL,
            SOURCE_LABEL,
            TRACK_LABEL,
            ARTIST_LABEL,
            ELAPSED_LABEL,
            PROG_TRACK_VIEW,
            PROG_FILL_VIEW,
            DURATION_LABEL,
            PREV_BTN,
            PLAY_PAUSE_BTN,
            NEXT_BTN,
        ] {
            let _: () = msg_send![view, addSubview: subview];
        }

        setup_menu_bar(view);
        refresh_ui();

        // 150ms UI tick for smooth equalizer bars, progress bar, and instant volume HUD.
        let _: id = msg_send![
            class!(NSTimer),
            scheduledTimerWithTimeInterval: 0.15_f64
            target: view
            selector: sel!(updateTick:)
            userInfo: nil
            repeats: YES
        ];

        window.setContentView_(view);
        window.orderFrontRegardless();

        app.run();
    }
}