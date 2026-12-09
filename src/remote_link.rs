//! Remote session link between two autoswitcher instances, used for RDP / VNC / VM setups.
//!
//! The two sides:
//!
//! * The *remote* instance (inside the RDP/VNC session, no duckyPad attached) runs its
//!   own rules engine and periodically sends the selected profile name.
//! * The *local* instance (the one with the physical duckyPad) applies the latest
//!   received profile, but only while the RDP/VNC viewer is the active window.
//!
//! Messages are small JSON datagrams sent over UDP (`{"v":1,"profile":"..."}` with an
//! optional HMAC-SHA256 `sig`). They are re-sent periodically (heartbeat) so that lost
//! packets are harmless, and so that the receiver knows the remote instance is still alive.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::bridge::event_log::record_system_event;
use crate::kwin::auto_switcher::SwitcherState;

pub const REMOTE_MODE_OFF: &str = "off";
pub const REMOTE_MODE_REMOTE: &str = "remote";
pub const REMOTE_MODE_LOCAL: &str = "local";

/// Legacy persisted mode strings from before the remote/local rename; still
/// accepted on load so existing `kwin_rules.json` files keep working.
const LEGACY_MODE_SENDER: &str = "sender";
const LEGACY_MODE_RECEIVER: &str = "receiver";

pub const DEFAULT_PORT: u16 = 52007;
pub const DEFAULT_LISTEN_ADDRESS: &str = "0.0.0.0";

pub const HEARTBEAT_SECONDS: f64 = 2.0;
pub const STALE_SECONDS: f64 = 10.0;
pub const MAX_PROFILE_NAME_LENGTH: usize = 32;
pub const MAX_REMOTE_ID_LENGTH: usize = 32;
pub const PROTOCOL_VERSION: i64 = 1;
pub const MAX_DATAGRAM_SIZE: usize = 1024;

const RECEIVER_POLL_MS: u64 = 500;
const SENDER_THREAD_NAME: &str = "duckydeck-remote-sender";
const RECEIVER_THREAD_NAME: &str = "duckydeck-remote-receiver";

// ---------------------------------------------------------------------------
// Wire protocol
// ---------------------------------------------------------------------------

fn sign(secret: &str, profile: &str) -> String {
    crate::paths::hmac_sha256_hex(secret.as_bytes(), profile.as_bytes())
}

/// Encodes one datagram. Profile names and sender IDs are truncated to 32 characters.
/// An empty `sender_id` omits the `id` key entirely.
pub fn encode_message(profile: &str, sender_id: &str, secret: &str) -> Vec<u8> {
    let profile: String = profile.chars().take(MAX_PROFILE_NAME_LENGTH).collect();
    let mut message = serde_json::json!({ "v": PROTOCOL_VERSION, "profile": profile });
    let sender_id: String = sender_id.chars().take(MAX_REMOTE_ID_LENGTH).collect();
    if !sender_id.is_empty() {
        message["id"] = Value::String(sender_id);
    }
    if !secret.is_empty() {
        message["sig"] = Value::String(sign(secret, &profile));
    }
    serde_json::to_vec(&message).unwrap_or_default()
}

/// One decoded datagram: the matched profile ('' means "no rule matched") and the
/// sender's self-declared ID (None when the sender sent no `id` key).
pub struct DecodedDatagram {
    pub profile: String,
    pub sender_id: Option<String>,
}

/// Decodes one datagram. Rejects oversized, non-JSON, wrong-version, invalid and
/// badly signed messages.
pub fn decode_message(data: &[u8], secret: &str) -> Result<DecodedDatagram, ()> {
    if data.len() > MAX_DATAGRAM_SIZE {
        return Err(());
    }
    let message: Value = serde_json::from_slice(data).map_err(|_| ())?;
    if !message.is_object() || message.get("v").and_then(Value::as_i64) != Some(PROTOCOL_VERSION) {
        return Err(());
    }
    // 0x00-0xFF only: profile names are written byte-wise into the 64-byte HID buffer.
    let profile = message.get("profile").and_then(Value::as_str).ok_or(())?;
    if profile.chars().count() > MAX_PROFILE_NAME_LENGTH
        || profile.chars().any(|ch| (ch as u32) > 0xFF)
    {
        return Err(());
    }
    let sender_id = match message.get("id") {
        None => None,
        Some(Value::Null) => None,
        Some(Value::String(id)) => {
            if id.is_empty() {
                None
            } else if id.chars().count() > MAX_REMOTE_ID_LENGTH
                || id.chars().any(|ch| (ch as u32) > 0xFF)
            {
                return Err(());
            } else {
                Some(id.to_string())
            }
        }
        Some(_) => return Err(()),
    };
    if !secret.is_empty() {
        let sig = message.get("sig").and_then(Value::as_str).ok_or(())?;
        // Constant-time comparison so signature timing cannot leak the secret.
        if !crate::paths::constant_time_str_eq(sig, &sign(secret, profile)) {
            return Err(());
        }
    }
    Ok(DecodedDatagram {
        profile: profile.to_string(),
        sender_id,
    })
}

// ---------------------------------------------------------------------------
// Viewer (one definition; every box is a comma-separated "match any" list)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewerMatch {
    /// App-name substrings, any of which matches.
    pub apps: Vec<String>,
    /// Window-title substrings, any of which matches.
    pub titles: Vec<String>,
}

/// Same matching semantics as autoswitch rules: case-insensitive substring filters,
/// AND-ed across app/title, OR-ed across the comma-separated alternatives within a
/// field. A viewer with no filters never matches.
pub fn viewer_matches(app_name: &str, window_title: &str, viewer: &ViewerMatch) -> bool {
    if !viewer_has_filter(viewer) {
        return false;
    }
    let app_lower = app_name.to_lowercase();
    let title_lower = window_title.to_lowercase();
    let app_ok = viewer.apps.is_empty() || viewer.apps.iter().any(|a| app_lower.contains(a));
    let title_ok =
        viewer.titles.is_empty() || viewer.titles.iter().any(|t| title_lower.contains(t));
    app_ok && title_ok
}

/// The viewer must filter on at least one app or title (settings-dialog check).
pub fn viewer_has_filter(viewer: &ViewerMatch) -> bool {
    !viewer.apps.is_empty() || !viewer.titles.is_empty()
}

/// Splits one comma-separated field into trimmed, lowercased alternatives. Empty
/// items are dropped so trailing commas and blanks stay harmless.
fn split_alternatives(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|part| part.trim().to_lowercase())
        .filter(|part| !part.is_empty())
        .collect()
}

/// Parses the viewer app/title boxes. Commas are "or": "mstsc, vncviewer" matches
/// either application name.
pub fn parse_viewer(apps_csv: &str, titles_csv: &str) -> ViewerMatch {
    ViewerMatch {
        apps: split_alternatives(apps_csv),
        titles: split_alternatives(titles_csv),
    }
}

/// Parses the allowed-sender-ID list (plain comma separation, no grouping).
pub fn parse_remote_ids(ids_csv: &str) -> Vec<String> {
    ids_csv
        .split(',')
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

// ---------------------------------------------------------------------------
// Mode
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteLinkMode {
    /// This instance drives its own duckyPad; no link traffic.
    Off,
    /// The remote instance (no duckyPad present): broadcasts the profile its
    /// local rules selected to the machine that owns the pad.
    Remote,
    /// The local instance (owns the duckyPad): applies profiles received from
    /// remote instances while a viewer window is foreground.
    Local,
}

impl RemoteLinkMode {
    pub fn as_str(self) -> &'static str {
        match self {
            RemoteLinkMode::Off => REMOTE_MODE_OFF,
            RemoteLinkMode::Remote => REMOTE_MODE_REMOTE,
            RemoteLinkMode::Local => REMOTE_MODE_LOCAL,
        }
    }

    /// Accepts both the current mode strings and the pre-rename legacy ones
    /// ("sender" → Remote, "receiver" → Local) so old configs migrate silently.
    pub fn from_str(value: &str) -> Self {
        match value.trim() {
            REMOTE_MODE_REMOTE | LEGACY_MODE_SENDER => RemoteLinkMode::Remote,
            REMOTE_MODE_LOCAL | LEGACY_MODE_RECEIVER => RemoteLinkMode::Local,
            _ => RemoteLinkMode::Off,
        }
    }
}

/// Normalizes a persisted mode string (unknown values fall back to off).
pub fn normalize_mode(mode: &str) -> String {
    RemoteLinkMode::from_str(mode).as_str().to_string()
}

static REMOTE_LINK_MODE: AtomicU8 = AtomicU8::new(0);

pub fn mode() -> RemoteLinkMode {
    match REMOTE_LINK_MODE.load(Ordering::SeqCst) {
        1 => RemoteLinkMode::Remote,
        2 => RemoteLinkMode::Local,
        _ => RemoteLinkMode::Off,
    }
}

fn store_mode(mode: RemoteLinkMode) {
    let value = match mode {
        RemoteLinkMode::Off => 0u8,
        RemoteLinkMode::Remote => 1,
        RemoteLinkMode::Local => 2,
    };
    REMOTE_LINK_MODE.store(value, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------
// Receiver slots (one slot per sender ID so several senders never overwrite each other)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RemoteSlot {
    pub profile: String,
    pub received_at: Instant,
    pub last_source: Option<IpAddr>,
}

/// Keyed by sender ID ("" = the default slot for ID-less senders).
type SlotMap = HashMap<String, RemoteSlot>;

static RECEIVER_SLOTS: OnceLock<Mutex<SlotMap>> = OnceLock::new();
static RECEIVER_VIEWER: OnceLock<Mutex<ViewerMatch>> = OnceLock::new();

fn slots_lock() -> &'static Mutex<SlotMap> {
    RECEIVER_SLOTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn viewer_lock() -> &'static Mutex<ViewerMatch> {
    RECEIVER_VIEWER.get_or_init(|| Mutex::new(ViewerMatch::default()))
}

/// Latest profile from the sender with the given ID, or None if there is none, it has
/// gone silent (older than STALE_SECONDS), or it sent "no rule matched".
pub fn slot_profile(slots: &SlotMap, sender_id: &str, now: Instant) -> Option<String> {
    let entry = slots.get(sender_id)?;
    if now.duration_since(entry.received_at) > Duration::from_secs_f64(STALE_SECONDS) {
        return None;
    }
    if entry.profile.is_empty() {
        return None;
    }
    Some(entry.profile.clone())
}

/// The freshest still-warm profile across all senders. Senders keep separate slots,
/// so they never overwrite each other; if two are active at once, the most recently
/// received profile wins.
pub fn freshest_slot_profile(slots: &SlotMap, now: Instant) -> Option<String> {
    slots
        .values()
        .filter(|slot| {
            now.duration_since(slot.received_at) <= Duration::from_secs_f64(STALE_SECONDS)
                && !slot.profile.is_empty()
        })
        .max_by_key(|slot| slot.received_at)
        .map(|slot| slot.profile.clone())
}

/// Validates and stores one datagram. Returns false for garbage, bad signatures,
/// and senders whose ID is not in `valid_remote_ids` (the user-defined list —
/// unknown IDs are ignored at ingest, so spoofed IDs cannot allocate slots).
pub fn handle_datagram(
    data: &[u8],
    source: IpAddr,
    secret: &str,
    valid_remote_ids: &[String],
    slots: &mut SlotMap,
    now: Instant,
) -> bool {
    let Ok(datagram) = decode_message(data, secret) else {
        return false;
    };
    let sender_id = datagram.sender_id.unwrap_or_default();
    if !valid_remote_ids.iter().any(|valid| *valid == sender_id) {
        return false;
    }
    if let Some(existing) = slots.get(&sender_id) {
        // User-managed IDs can collide (e.g. cloned guests): make that loud instead
        // of letting two senders silently fight over one slot.
        if let Some(previous) = existing.last_source {
            if previous != source {
                record_system_event(
                    "WARN",
                    "REMOTE_LINK",
                    format!(
                        "Sender ID '{}' received from {} but previously from {previous} — two senders may share this ID",
                        if sender_id.is_empty() {
                            "<default>"
                        } else {
                            &sender_id
                        },
                        source
                    ),
                );
            }
        }
    }
    slots.insert(
        sender_id,
        RemoteSlot {
            profile: datagram.profile,
            received_at: now,
            last_source: Some(source),
        },
    );
    true
}

/// True while a configured viewer window is the locally active window (local mode
/// only). The pad follows remote profiles only while this is true.
/// True while a configured viewer window is the locally active window (local mode
/// only). The pad follows remote profiles only while this is true.
pub fn local_viewer_active(class: &str, caption: &str) -> bool {
    if mode() != RemoteLinkMode::Local {
        return false;
    }
    let viewer = viewer_lock().lock();
    viewer
        .map(|guard| viewer_matches(class, caption, &guard))
        .unwrap_or(false)
}

/// The remote profile that should drive the pad for this window (viewer match with a
/// fresh non-empty slot), or None to fall back to local rules.
pub fn local_profile_for_window(class: &str, caption: &str) -> Option<String> {
    if !local_viewer_active(class, caption) {
        return None;
    }
    let slots = slots_lock().lock().ok()?;
    freshest_slot_profile(&slots, Instant::now())
}

// ---------------------------------------------------------------------------
// Sender
// ---------------------------------------------------------------------------

enum SenderCmd {
    Set { profile: String, immediate: bool },
}

/// Cheap and non-blocking. Sends immediately when the profile changed or the focused
/// window changed, otherwise the profile is only repeated as a periodic heartbeat.
pub fn remote_set_profile(profile: &str, immediate: bool) {
    if mode() != RemoteLinkMode::Remote {
        return;
    }
    let Some(handle) = REMOTE_LINK.get().and_then(|guard| guard.lock().ok()) else {
        return;
    };
    let Some(link) = handle.as_ref() else {
        return;
    };
    let Some(tx) = link.sender_tx.as_ref() else {
        return;
    };
    let _ = tx.send(SenderCmd::Set {
        profile: profile.to_string(),
        immediate,
    });
}

fn resolve_target(host: &str, port: u16) -> std::io::Result<SocketAddr> {
    use std::io::ErrorKind;
    (host, port).to_socket_addrs()?.next().ok_or_else(|| {
        std::io::Error::new(ErrorKind::Other, "address resolution returned no results")
    })
}

fn send_profile(
    sock: &mut Option<UdpSocket>,
    host: &str,
    port: u16,
    profile: &str,
    sender_id: &str,
    secret: &str,
    last_error: &mut String,
) {
    let outcome = (|| -> Result<(), std::io::Error> {
        if sock.is_none() {
            let target = resolve_target(host, port)?;
            let local = if target.is_ipv4() {
                "0.0.0.0:0"
            } else {
                "[::]:0"
            };
            *sock = Some(UdpSocket::bind(local)?);
        }
        let data = encode_message(profile, sender_id, secret);
        let target = resolve_target(host, port)?;
        sock.as_ref()
            .expect("socket was just created")
            .send_to(&data, target)?;
        Ok(())
    })();
    match outcome {
        Ok(()) => last_error.clear(),
        Err(e) => {
            let msg = e.to_string();
            if msg != *last_error {
                record_system_event("ERROR", "REMOTE_LINK", format!("remote sender: {msg}"));
                *last_error = msg;
            }
            // Stateless UDP needs no reconnection logic: recreate the socket next time.
            *sock = None;
        }
    }
}

fn run_sender_thread(
    rx: Receiver<SenderCmd>,
    stop: Arc<AtomicBool>,
    host: String,
    port: u16,
    sender_id: String,
    secret: String,
) {
    let heartbeat = Duration::from_secs_f64(HEARTBEAT_SECONDS);
    let mut profile = String::new();
    let mut sock: Option<UdpSocket> = None;
    let mut last_error = String::new();
    let mut next_heartbeat = Instant::now() + heartbeat;
    while !stop.load(Ordering::SeqCst) {
        let now = Instant::now();
        let wait = next_heartbeat.saturating_duration_since(now);
        let woke_for_change = match rx.recv_timeout(wait) {
            Ok(SenderCmd::Set {
                profile: new_profile,
                immediate,
            }) => {
                let changed = new_profile != profile;
                if changed || immediate {
                    profile = new_profile;
                    true
                } else {
                    // Same profile without a focus change: nothing new to send, so keep
                    // waiting instead of resetting the heartbeat clock.
                    continue;
                }
            }
            Err(RecvTimeoutError::Timeout) => true,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if woke_for_change {
            send_profile(
                &mut sock,
                &host,
                port,
                &profile,
                &sender_id,
                &secret,
                &mut last_error,
            );
            next_heartbeat = Instant::now() + heartbeat;
        }
    }
}

// ---------------------------------------------------------------------------
// Receiver threads
// ---------------------------------------------------------------------------

fn run_receiver_thread(
    socket: UdpSocket,
    stop: Arc<AtomicBool>,
    secret: String,
    valid_remote_ids: Arc<Vec<String>>,
) {
    let _ = socket.set_read_timeout(Some(Duration::from_millis(RECEIVER_POLL_MS)));
    let mut buf = [0u8; MAX_DATAGRAM_SIZE + 1];
    while !stop.load(Ordering::SeqCst) {
        match socket.recv_from(&mut buf) {
            Ok((n, source)) => {
                if let Ok(mut slots) = slots_lock().lock() {
                    handle_datagram(
                        &buf[..n],
                        source.ip(),
                        &secret,
                        &valid_remote_ids,
                        &mut slots,
                        Instant::now(),
                    );
                }
            }
            // Read timeout: loop back around to check the stop flag.
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

// ---------------------------------------------------------------------------
// Lifecycle (mirrors the REST API server start/stop pattern in api_server.rs)
// ---------------------------------------------------------------------------

pub struct RemoteLinkConfig {
    pub mode_str: String,
    pub host: String,
    pub port: u16,
    pub listen_address: String,
    pub viewer_apps: String,
    pub viewer_titles: String,
    pub viewer_ids: String,
    pub sender_id: String,
    pub secret: String,
}

impl RemoteLinkConfig {
    pub fn from_state(state: &SwitcherState) -> Self {
        Self {
            mode_str: state.remote_link_mode.clone(),
            host: state.remote_link_host.trim().to_string(),
            port: state.remote_link_port,
            listen_address: state.remote_link_listen_address.trim().to_string(),
            viewer_apps: state.remote_link_viewer_apps.clone(),
            viewer_titles: state.remote_link_viewer_titles.clone(),
            viewer_ids: state.remote_link_viewer_ids.clone(),
            sender_id: state.remote_link_sender_id.trim().to_string(),
            secret: state.remote_link_secret.clone(),
        }
    }
}

struct RemoteLinkHandle {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    sender_tx: Option<Sender<SenderCmd>>,
}

static REMOTE_LINK: OnceLock<Mutex<Option<RemoteLinkHandle>>> = OnceLock::new();
static REMOTE_LINK_STATUS: OnceLock<Mutex<String>> = OnceLock::new();

fn link_lock() -> &'static Mutex<Option<RemoteLinkHandle>> {
    REMOTE_LINK.get_or_init(|| Mutex::new(None))
}

fn set_status(status: &str) {
    if let Ok(mut guard) = REMOTE_LINK_STATUS
        .get_or_init(|| Mutex::new(String::new()))
        .lock()
    {
        *guard = status.to_string();
    }
}

pub fn current_status() -> String {
    REMOTE_LINK_STATUS
        .get_or_init(|| Mutex::new(REMOTE_MODE_OFF.to_string()))
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_else(|_| REMOTE_MODE_OFF.to_string())
}

pub fn stop_remote_link() {
    // Take the handle out first so joins never happen under the lock.
    let handle = link_lock().lock().ok().and_then(|mut guard| guard.take());
    store_mode(RemoteLinkMode::Off);
    if let Some(handle) = handle {
        handle.stop.store(true, Ordering::SeqCst);
        for thread in handle.threads {
            let _ = thread.join();
        }
    }
    set_status(REMOTE_MODE_OFF);
}

/// Starts (or hot-restarts) the remote/local link services. Bind failures tear everything
/// down and surface through the returned error and the ERROR status.
pub fn start_or_restart_remote_link(config: &RemoteLinkConfig) -> Result<String, String> {
    stop_remote_link();

    let parsed_mode = RemoteLinkMode::from_str(&config.mode_str);
    if parsed_mode == RemoteLinkMode::Off {
        return Ok(REMOTE_MODE_OFF.to_string());
    }

    let stop = Arc::new(AtomicBool::new(false));
    let mut threads = Vec::new();
    let mut sender_tx: Option<Sender<SenderCmd>> = None;

    let result = (|| -> Result<String, String> {
        match parsed_mode {
            RemoteLinkMode::Remote => {
                if config.host.is_empty() {
                    return Err("Remote mode needs a destination address".to_string());
                }
                let (tx, rx) = std::sync::mpsc::channel();
                sender_tx = Some(tx);
                let thread_stop = Arc::clone(&stop);
                let host = config.host.clone();
                let secret = config.secret.clone();
                let port = config.port;
                let sender_id = config.sender_id.clone();
                let thread = std::thread::Builder::new()
                    .name(SENDER_THREAD_NAME.to_string())
                    .spawn(move || {
                        run_sender_thread(rx, thread_stop, host, port, sender_id, secret)
                    })
                    .map_err(|e| format!("Failed starting remote sender thread: {e}"))?;
                threads.push(thread);
                Ok(format!(
                    "REMOTE sending profiles to {}:{}",
                    config.host, config.port
                ))
            }
            RemoteLinkMode::Local => {
                let viewer = parse_viewer(&config.viewer_apps, &config.viewer_titles);
                if !viewer_has_filter(&viewer) {
                    return Err("Local mode needs at least one viewer app/title filter".to_string());
                }
                let addr = (config.listen_address.as_str(), config.port)
                    .to_socket_addrs()
                    .map_err(|e| format!("Failed resolving '{}': {e}", config.listen_address))?
                    .next()
                    .ok_or_else(|| format!("Failed resolving '{}'", config.listen_address))?;
                let socket = UdpSocket::bind(addr).map_err(|e| {
                    format!(
                        "Failed binding {}:{}: {e}",
                        config.listen_address, config.port
                    )
                })?;
                let valid_remote_ids: Arc<Vec<String>> =
                    Arc::new(parse_remote_ids(&config.viewer_ids));
                if let Ok(mut guard) = viewer_lock().lock() {
                    *guard = viewer;
                }
                let thread_stop = Arc::clone(&stop);
                let secret = config.secret.clone();
                let thread = std::thread::Builder::new()
                    .name(RECEIVER_THREAD_NAME.to_string())
                    .spawn(move || {
                        run_receiver_thread(socket, thread_stop, secret, valid_remote_ids)
                    })
                    .map_err(|e| format!("Failed starting local receiver thread: {e}"))?;
                threads.push(thread);
                Ok(format!(
                    "LOCAL receiving on {}:{}",
                    config.listen_address, config.port
                ))
            }
            RemoteLinkMode::Off => Ok(REMOTE_MODE_OFF.to_string()),
        }
    })();

    match result {
        Ok(status) => {
            store_mode(parsed_mode);
            if let Ok(mut guard) = link_lock().lock() {
                *guard = Some(RemoteLinkHandle {
                    stop,
                    threads,
                    sender_tx,
                });
            }
            set_status(&status);
            Ok(status)
        }
        Err(msg) => {
            // Any threads spawned before the failure must still see the stop signal.
            stop.store(true, Ordering::SeqCst);
            set_status(&format!("ERROR, see Remote Link settings ({msg})"));
            Err(msg)
        }
    }
}

/// Re-reads the persisted config and hot-restarts the services without an app restart.
pub fn sync_remote_link_from_state(state: &Arc<Mutex<SwitcherState>>) -> Result<String, String> {
    let config = state
        .lock()
        .map(|st| RemoteLinkConfig::from_state(&st))
        .map_err(|_| "switcher state poisoned".to_string())?;
    let status = start_or_restart_remote_link(&config)?;
    Ok(status)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mode_string_migration() {
        // New strings.
        assert_eq!(RemoteLinkMode::from_str("remote"), RemoteLinkMode::Remote);
        assert_eq!(RemoteLinkMode::from_str("local"), RemoteLinkMode::Local);
        assert_eq!(RemoteLinkMode::from_str("off"), RemoteLinkMode::Off);
        // Pre-rename persisted strings keep loading after the rename.
        assert_eq!(RemoteLinkMode::from_str("sender"), RemoteLinkMode::Remote);
        assert_eq!(RemoteLinkMode::from_str("receiver"), RemoteLinkMode::Local);
        // Whitespace and unknown values behave as before.
        assert_eq!(RemoteLinkMode::from_str(" local "), RemoteLinkMode::Local);
        assert_eq!(RemoteLinkMode::from_str("bogus"), RemoteLinkMode::Off);
        // Serialized values are always the new strings.
        assert_eq!(RemoteLinkMode::Remote.as_str(), "remote");
        assert_eq!(RemoteLinkMode::Local.as_str(), "local");
        assert_eq!(normalize_mode("sender"), "remote");
        assert_eq!(normalize_mode("receiver"), "local");
    }

    #[test]
    fn test_round_trip() {
        assert_eq!(
            decode_message(&encode_message("VS Code", "", ""), "")
                .unwrap()
                .profile,
            "VS Code"
        );
    }

    #[test]
    fn test_empty_profile_means_no_match() {
        assert_eq!(
            decode_message(&encode_message("", "", ""), "")
                .unwrap()
                .profile,
            ""
        );
    }

    #[test]
    fn test_sender_id_round_trip() {
        let decoded = decode_message(&encode_message("VS Code", "work-pc", ""), "").unwrap();
        assert_eq!(decoded.profile, "VS Code");
        assert_eq!(decoded.sender_id.as_deref(), Some("work-pc"));
        // Empty sender ID omits the key entirely.
        assert_eq!(
            decode_message(&encode_message("VS Code", "", ""), "")
                .unwrap()
                .sender_id,
            None
        );
        // A datagram without an `id` key decodes with a None sender ID.
        let idless_datagram = serde_json::json!({ "v": 1, "profile": "Firefox" }).to_string();
        let decoded = decode_message(idless_datagram.as_bytes(), "").unwrap();
        assert_eq!(decoded.profile, "Firefox");
        assert_eq!(decoded.sender_id, None);
    }

    #[test]
    fn test_sender_id_validation() {
        // Non-string id is rejected.
        let data = serde_json::json!({ "v": 1, "profile": "x", "id": 5 }).to_string();
        assert!(decode_message(data.as_bytes(), "").is_err());
        // Over-long ids are truncated at encode time.
        let long_id = "a".repeat(40);
        let decoded = decode_message(&encode_message("p", &long_id, ""), "").unwrap();
        assert_eq!(
            decoded.sender_id.unwrap().chars().count(),
            MAX_REMOTE_ID_LENGTH
        );
    }

    #[test]
    fn test_signature() {
        let data = encode_message("VS Code", "", "s3cret");
        assert_eq!(decode_message(&data, "s3cret").unwrap().profile, "VS Code");
        assert!(decode_message(&data, "wrong").is_err());
        assert!(decode_message(&encode_message("VS Code", "", ""), "s3cret").is_err());
    }

    #[test]
    fn test_garbage_rejected() {
        for data in [
            &b""[..],
            b"\xff\xfe",
            b"[]",
            br#"{"v": 2, "profile": "x"}"#,
            br#"{"v": 1, "profile": 5}"#,
            &[b'x'; 5000][..],
        ] {
            assert!(decode_message(data, "").is_err(), "should reject: {data:?}");
        }
    }

    #[test]
    fn test_profile_truncated_to_32_chars() {
        let long = "a".repeat(40);
        let encoded = encode_message(&long, "", "");
        let decoded = decode_message(&encoded, "").unwrap();
        assert_eq!(decoded.profile.chars().count(), MAX_PROFILE_NAME_LENGTH);
    }

    #[test]
    fn test_profile_chars_above_ff_rejected() {
        let data = serde_json::json!({ "v": 1, "profile": "PC–B" }).to_string();
        // en-dash is U+2013 (> 0xFF) -> rejected: names are written byte-wise into the
        // 8-bit HID buffer, so anything above 0xFF would be corrupted.
        assert!(decode_message(data.as_bytes(), "").is_err());
    }

    #[test]
    fn test_viewer_matching() {
        let single = parse_viewer("mstsc", "");
        assert!(viewer_matches("mstsc.exe", "Remote Desktop", &single));
        assert!(!viewer_matches("code.exe", "x", &single));
        // Case-insensitive substring, same as autoswitch rules.
        let titled = parse_viewer("mstsc", "pc-b");
        assert!(viewer_matches(
            "mstsc.exe",
            "pc-b - Remote Desktop",
            &titled
        ));
        assert!(!viewer_matches("mstsc.exe", "pc-c", &titled));
    }

    #[test]
    fn test_viewer_alternatives_match_any() {
        let viewer = parse_viewer("mstsc, vncviewer", "Remote Desktop, VNC");
        assert!(viewer_matches(
            "mstsc.exe",
            "pc-b - Remote Desktop",
            &viewer
        ));
        assert!(viewer_matches("vncviewer.exe", "some VNC session", &viewer));
        // App alternatives are OR-ed, title alternatives are OR-ed, fields AND-ed.
        assert!(!viewer_matches("code.exe", "some VNC session", &viewer));
    }

    #[test]
    fn test_viewer_no_filters_never_matches() {
        let viewer = parse_viewer("", "");
        assert!(!viewer_has_filter(&viewer));
        assert!(!viewer_matches("anything", "anything", &viewer));
    }

    #[test]
    fn test_parse_remote_ids() {
        assert_eq!(
            parse_remote_ids("work-pc, home-pc"),
            vec!["work-pc".to_string(), "home-pc".to_string()]
        );
        // Blanks and whitespace stay harmless; no grouping, no positional pairing.
        assert!(parse_remote_ids("").is_empty());
        assert_eq!(
            parse_remote_ids(" work-pc ,, home-pc "),
            vec!["work-pc".to_string(), "home-pc".to_string()]
        );
    }

    #[test]
    fn test_freshest_slot_profile() {
        let mut slots: SlotMap = HashMap::new();
        let base = Instant::now().checked_sub(Duration::from_secs(10)).unwrap();
        let stamp = |secs: u64| base.checked_add(Duration::from_secs(secs)).unwrap();
        slots.insert(
            "work-pc".to_string(),
            RemoteSlot {
                profile: "Firefox".to_string(),
                received_at: stamp(1),
                last_source: None,
            },
        );
        slots.insert(
            "home-pc".to_string(),
            RemoteSlot {
                profile: "OBS".to_string(),
                received_at: stamp(2),
                last_source: None,
            },
        );
        // The most recently received non-empty profile wins.
        assert_eq!(
            freshest_slot_profile(&slots, stamp(3)),
            Some("OBS".to_string())
        );
        // Empty profiles ("no rule matched") never win.
        slots.get_mut("home-pc").unwrap().profile = String::new();
        assert_eq!(
            freshest_slot_profile(&slots, stamp(3)),
            Some("Firefox".to_string())
        );
        // Stale slots drop out entirely.
        assert_eq!(freshest_slot_profile(&slots, stamp(20)), None);
    }

    #[test]
    fn test_datagram_sender_id_admission() {
        let mut slots: SlotMap = HashMap::new();
        let valid_ids = vec!["work-pc".to_string()];
        let now = Instant::now();
        // An unknown sender ID is ignored at ingest: it cannot allocate a slot.
        assert!(!handle_datagram(
            &encode_message("Firefox", "unknown-pc", "k"),
            "10.0.0.1".parse().unwrap(),
            "k",
            &valid_ids,
            &mut slots,
            now,
        ));
        assert_eq!(slot_profile(&slots, "unknown-pc", now), None);
        // An ID-less datagram is only admitted when "" is in the list.
        let no_id = encode_message("Firefox", "", "k");
        assert!(!handle_datagram(
            &no_id,
            "10.0.0.1".parse().unwrap(),
            "k",
            &valid_ids,
            &mut slots,
            now,
        ));
        let valid_ids = vec!["work-pc".to_string(), String::new()];
        assert!(handle_datagram(
            &no_id,
            "10.0.0.1".parse().unwrap(),
            "k",
            &valid_ids,
            &mut slots,
            now,
        ));
        assert_eq!(slot_profile(&slots, "", now), Some("Firefox".to_string()));
    }

    #[test]
    fn test_handle_datagram_and_staleness() {
        let mut slots: SlotMap = HashMap::new();
        let valid_ids = vec![String::new()];
        let good = encode_message("VS Code", "", "k");
        let now = Instant::now();
        let denied = now.checked_sub(Duration::from_secs(10)).unwrap();
        // Unsigned messages are rejected when a secret is configured.
        assert!(!handle_datagram(
            &encode_message("VS Code", "", ""),
            "10.0.0.1".parse().unwrap(),
            "k",
            &valid_ids,
            &mut slots,
            denied,
        ));
        assert_eq!(slot_profile(&slots, "", now), None);
        assert!(handle_datagram(
            &good,
            "10.0.0.1".parse().unwrap(),
            "k",
            &valid_ids,
            &mut slots,
            denied,
        ));
        assert_eq!(
            slot_profile(
                &slots,
                "",
                denied.checked_add(Duration::from_secs(1)).unwrap()
            ),
            Some("VS Code".to_string())
        );
        let stale = denied
            .checked_add(Duration::from_secs_f64(STALE_SECONDS + 1.0))
            .unwrap();
        assert_eq!(slot_profile(&slots, "", stale), None);
        // An empty profile means "no rule matched" and behaves like a silent sender.
        assert!(handle_datagram(
            &encode_message("", "", "k"),
            "10.0.0.1".parse().unwrap(),
            "k",
            &valid_ids,
            &mut slots,
            denied.checked_add(Duration::from_secs(2)).unwrap(),
        ));
        assert_eq!(
            slot_profile(
                &slots,
                "",
                denied.checked_add(Duration::from_secs(3)).unwrap()
            ),
            None
        );
    }

    #[test]
    fn test_per_sender_id_slots() {
        let mut slots: SlotMap = HashMap::new();
        let valid_ids = vec!["work-pc".to_string(), "home-pc".to_string()];
        let base = Instant::now().checked_sub(Duration::from_secs(10)).unwrap();
        assert!(handle_datagram(
            &encode_message("Firefox", "work-pc", "k"),
            "10.0.0.1".parse().unwrap(),
            "k",
            &valid_ids,
            &mut slots,
            base,
        ));
        assert!(handle_datagram(
            &encode_message("Autohotkey", "home-pc", "k"),
            "10.0.0.1".parse().unwrap(),
            "k",
            &valid_ids,
            &mut slots,
            base,
        ));
        let plus_one = base.checked_add(Duration::from_secs(1)).unwrap();
        assert_eq!(
            slot_profile(&slots, "work-pc", plus_one),
            Some("Firefox".to_string())
        );
        assert_eq!(
            slot_profile(&slots, "home-pc", plus_one),
            Some("Autohotkey".to_string())
        );
        // Slots age independently: refreshing home-pc does not keep work-pc alive.
        assert!(handle_datagram(
            &encode_message("Autohotkey", "home-pc", "k"),
            "10.0.0.1".parse().unwrap(),
            "k",
            &valid_ids,
            &mut slots,
            base.checked_add(Duration::from_secs_f64(STALE_SECONDS))
                .unwrap(),
        ));
        let stale = base
            .checked_add(Duration::from_secs_f64(STALE_SECONDS + 1.0))
            .unwrap();
        assert_eq!(slot_profile(&slots, "work-pc", stale), None);
        assert_eq!(
            slot_profile(&slots, "home-pc", stale),
            Some("Autohotkey".to_string())
        );
    }

    #[test]
    fn test_sender_to_receiver_over_udp() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = receiver.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let valid_ids = Arc::new(vec!["guest-a".to_string()]);
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            run_receiver_thread(receiver, thread_stop, "k".to_string(), valid_ids)
        });
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender
            .send_to(
                &encode_message("VS Code", "guest-a", "k"),
                ("127.0.0.1", port),
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let slots = slots_lock().lock().unwrap();
            if slot_profile(&slots, "guest-a", Instant::now()).as_deref() == Some("VS Code") {
                break;
            }
            drop(slots);
            assert!(
                Instant::now() < deadline,
                "receiver never stored the profile"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        stop.store(true, Ordering::SeqCst);
        thread.join().unwrap();
    }

    #[test]
    fn test_sender_immediate_and_heartbeat_timing() {
        let sink = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = sink.local_addr().unwrap().port();
        let _ = sink.set_read_timeout(Some(Duration::from_millis(200)));
        let (tx, rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            run_sender_thread(
                rx,
                thread_stop,
                "127.0.0.1".to_string(),
                port,
                "guest-a".to_string(),
                String::new(),
            )
        });
        tx.send(SenderCmd::Set {
            profile: "A".into(),
            immediate: true,
        })
        .unwrap();
        assert!(
            recv_one(&sink, Duration::from_millis(1500)),
            "profile change must be sent immediately"
        );
        tx.send(SenderCmd::Set {
            profile: "B".into(),
            immediate: false,
        })
        .unwrap();
        assert!(
            recv_one(&sink, Duration::from_millis(1500)),
            "changed profile must be sent immediately"
        );
        // Same profile, no focus change: no immediate datagram, only the heartbeat.
        tx.send(SenderCmd::Set {
            profile: "B".into(),
            immediate: false,
        })
        .unwrap();
        assert!(
            !recv_one(&sink, Duration::from_millis(400)),
            "unchanged profile must not re-send immediately"
        );
        assert!(
            recv_one(&sink, Duration::from_millis(2500)),
            "heartbeat must arrive within one heartbeat period"
        );
        stop.store(true, Ordering::SeqCst);
        let _ = tx.send(SenderCmd::Set {
            profile: String::new(),
            immediate: false,
        });
        thread.join().unwrap();
    }

    fn recv_one(sink: &UdpSocket, timeout: Duration) -> bool {
        let mut buf = [0u8; 2048];
        let _ = sink.set_read_timeout(Some(timeout));
        matches!(sink.recv_from(&mut buf), Ok(_))
    }
}
