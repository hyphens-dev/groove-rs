//! Out-of-process plugin host.
//!
//! Plugins are external programs described by a `plugin.json` manifest in
//! their own directory. The host speaks JSON-lines over the plugin's
//! stdin/stdout: one JSON object per line, spawned per invocation. This
//! avoids Rust dylib ABI instability entirely and means a crashing or
//! hanging plugin can never take the player down — every call runs with a
//! timeout and the child is killed on expiry.
//!
//! Protocol (host -> plugin, one line, then stdin is closed):
//!   event:   {"type":"event","event":"track_changed","track":{...}}
//!   request: {"type":"request","id":1,"method":"lyrics","track":{...}}
//! Protocol (plugin -> host, requests only, one line):
//!   {"id":1,"result":{"lyrics":"[00:01.00]..."}}   or   {"id":1,"result":null}
//!
//! Plugins are disabled by default; the user enables them in Settings,
//! which persists ids in `config.plugins.enabled`.

use crate::model::Track;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Manifest file name inside each plugin directory.
pub const MANIFEST_NAME: &str = "plugin.json";
/// Hard caps so a hostile/broken plugin cannot exhaust memory or hang us.
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_PLUGINS: usize = 128;
pub const EVENT_TIMEOUT: Duration = Duration::from_secs(3);
pub const LYRICS_TIMEOUT: Duration = Duration::from_secs(5);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Wire protocol version sent as `"protocol":1` on every line. Manifests
/// without `protocol_version` are treated as v1 (pre-versioning plugins).
pub const PROTOCOL_VERSION: u32 = 1;

/// What a plugin declares it can do in its manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    /// Receive playback events (track_changed / paused / resumed).
    Events,
    /// Answer `lyrics` requests for tracks without local lyrics.
    Lyrics,
    /// Answer `metadata` requests to fill missing track fields.
    Metadata,
    /// Receive `scrobble` notifications once a track is played enough.
    Scrobble,
    /// Answer `eq_presets` requests with named EQ presets.
    EqPreset,
    /// Answer `themes` requests with named color themes.
    Theme,
    /// Answer `now_playing_info` requests with extra text/tags for a track.
    NowPlayingInfo,
    /// Answer `badge` requests with a short status badge text.
    Badge,
}

impl Capability {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "events" => Some(Self::Events),
            "lyrics" => Some(Self::Lyrics),
            "metadata" => Some(Self::Metadata),
            "scrobble" => Some(Self::Scrobble),
            "eq-preset" => Some(Self::EqPreset),
            "theme" => Some(Self::Theme),
            "now-playing-info" => Some(Self::NowPlayingInfo),
            "badge" => Some(Self::Badge),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Events => "播放事件",
            Self::Lyrics => "歌词提供",
            Self::Metadata => "元数据补充",
            Self::Scrobble => "播放统计",
            Self::EqPreset => "EQ 预设",
            Self::Theme => "主题",
            Self::NowPlayingInfo => "正在播放附加信息",
            Self::Badge => "状态徽标",
        }
    }
}

/// Parsed, validated `plugin.json`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Manifest {
    /// Declared protocol version; absent = 1 (legacy plugins).
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    /// Entry command as an argv array — never a shell string, so there is
    /// no command concatenation to inject into. `entry[0]` is resolved
    /// relative to the plugin directory when it contains a path separator
    /// or exists there; otherwise it is looked up on PATH.
    pub entry: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

fn default_protocol_version() -> u32 { 1 }

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let m: Manifest = serde_json::from_str(text).map_err(|e| format!("JSON 无效: {e}"))?;
        m.validate()?;
        Ok(m)
    }

    fn validate(&self) -> Result<(), String> {
        let id_ok = !self.id.is_empty()
            && self.id.len() <= 64
            && self.id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !id_ok {
            return Err("id 须为 1-64 位字母/数字/-/_/.".into());
        }
        if self.name.trim().is_empty() || self.name.len() > 128 {
            return Err("name 为空或过长".into());
        }
        if self.entry.is_empty() || self.entry.len() > 16 {
            return Err("entry 须为 1-16 个元素的命令数组".into());
        }
        if self.entry.iter().any(|a| a.is_empty() || a.len() > 512) {
            return Err("entry 参数为空或过长".into());
        }
        if self.protocol_version == 0 || self.protocol_version > PROTOCOL_VERSION {
            return Err(format!("不支持的 protocol_version: {}（宿主支持 ≤{PROTOCOL_VERSION}）", self.protocol_version));
        }
        if self.capabilities.is_empty() {
            return Err("capabilities 至少声明一项（events / lyrics / metadata / scrobble / eq-preset / theme / now-playing-info / badge）".into());
        }
        for c in &self.capabilities {
            if Capability::parse(c).is_none() {
                return Err(format!("未知能力: {c}"));
            }
        }
        Ok(())
    }

    pub fn has(&self, cap: Capability) -> bool {
        self.capabilities.iter().any(|c| Capability::parse(c) == Some(cap))
    }

    pub fn capability_labels(&self) -> String {
        self.capabilities
            .iter()
            .filter_map(|c| Capability::parse(c))
            .map(|c| c.label())
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// A plugin found on disk (not necessarily enabled).
#[derive(Clone, Debug)]
pub struct DiscoveredPlugin {
    pub manifest: Manifest,
    pub dir: PathBuf,
}

#[derive(Default)]
pub struct Discovery {
    pub plugins: Vec<DiscoveredPlugin>,
    /// Human-readable problems (bad manifest, duplicate id, ...). Surfaced
    /// in Settings > Debug instead of failing startup.
    pub errors: Vec<String>,
}

/// Scan `search_paths` plus `default_dir`. Each path may be a plugin
/// directory itself (contains plugin.json) or a container whose immediate
/// subdirectories are plugin directories.
pub fn discover(search_paths: &[String], default_dir: &Path) -> Discovery {
    let mut out = Discovery::default();
    let mut roots: Vec<PathBuf> = search_paths.iter().map(PathBuf::from).collect();
    roots.push(default_dir.to_path_buf());
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let mut candidates = vec![root.clone()];
        if let Ok(entries) = std::fs::read_dir(&root) {
            let mut subs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            subs.sort();
            candidates.extend(subs);
        }
        for dir in candidates {
            if out.plugins.len() >= MAX_PLUGINS {
                out.errors.push(format!("插件数量超过上限 {MAX_PLUGINS}，其余已忽略"));
                return out;
            }
            let manifest_path = dir.join(MANIFEST_NAME);
            if !manifest_path.is_file() {
                continue;
            }
            match load_manifest(&manifest_path) {
                Ok(manifest) => {
                    if out.plugins.iter().any(|p| p.manifest.id == manifest.id) {
                        out.errors.push(format!(
                            "{}: 插件 id 重复（{}），已跳过",
                            dir.display(),
                            manifest.id
                        ));
                        continue;
                    }
                    out.plugins.push(DiscoveredPlugin { manifest, dir });
                }
                Err(e) => out.errors.push(format!("{}: {e}", manifest_path.display())),
            }
        }
    }
    out.plugins.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
    out
}

fn load_manifest(path: &Path) -> Result<Manifest, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_MANIFEST_BYTES {
        return Err("manifest 过大".into());
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    Manifest::parse(&text)
}

/// Track metadata sent to plugins.
#[derive(Clone, Debug, Serialize)]
pub struct TrackInfo {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub duration_secs: f64,
    pub year: Option<u32>,
    pub genre: String,
    pub path: String,
    pub format: String,
}

impl From<&Track> for TrackInfo {
    fn from(t: &Track) -> Self {
        Self {
            title: t.display_title().to_string(),
            artist: t.display_artist().to_string(),
            album: t.display_album().to_string(),
            album_artist: t.album_artist.clone(),
            duration_secs: t.duration.as_secs_f64(),
            year: t.year,
            genre: t.genre.clone(),
            path: t.path.to_string_lossy().to_string(),
            format: t.format.clone(),
        }
    }
}

/// Build the event line sent to `events` plugins.
pub fn event_line(event: &str, track: &TrackInfo) -> String {
    serde_json::json!({"type": "event", "protocol": PROTOCOL_VERSION, "event": event, "track": track}).to_string()
}

/// Build the lyrics request line.
pub fn lyrics_request_line(track: &TrackInfo) -> String {
    serde_json::json!({"type": "request", "protocol": PROTOCOL_VERSION, "id": 1, "method": "lyrics", "track": track})
        .to_string()
}

/// Parse a lyrics response line. `None` = no lyrics / malformed / oversized.
pub fn parse_lyrics_response(line: &str) -> Option<String> {
    if line.len() > MAX_RESPONSE_BYTES {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let text = v.get("result")?.get("lyrics")?.as_str()?;
    if text.trim().is_empty() || text.len() > MAX_RESPONSE_BYTES {
        return None;
    }
    Some(text.to_string())
}

/// Interpreter fallbacks for a bare `python3`/`python` entry. On Windows
/// the python.org installer provides `python` and the `py` launcher, while
/// `python3` is often only the Microsoft Store stub, so the examples'
/// `python3` entry would fail or open the Store there. Each candidate is
/// (program, extra leading args); tried in order on NotFound only.
fn interpreter_candidates(program: &str) -> Vec<(String, Vec<&'static str>)> {
    let bare = !program.contains('/') && !program.contains('\\');
    #[cfg(target_os = "windows")]
    if bare && (program.eq_ignore_ascii_case("python3") || program.eq_ignore_ascii_case("python")) {
        return vec![
            ("python".to_string(), vec![]),
            ("py".to_string(), vec!["-3"]),
            ("python3".to_string(), vec![]),
        ];
    }
    let _ = bare;
    vec![(program.to_string(), vec![])]
}

fn spawn_plugin(plugin: &DiscoveredPlugin) -> std::io::Result<Child> {
    let entry = &plugin.manifest.entry;
    let mut last_err: Option<std::io::Error> = None;
    for (name, lead_args) in interpreter_candidates(&entry[0]) {
        let program = resolve_program(&name, &plugin.dir);
        let mut cmd;
        // Windows cannot exec .bat/.cmd directly; route those through cmd.exe
        // with the script as a single argument (still no shell concatenation
        // of plugin-controlled strings beyond argv).
        #[cfg(target_os = "windows")]
        {
            let lower = program.to_string_lossy().to_lowercase();
            if lower.ends_with(".bat") || lower.ends_with(".cmd") {
                cmd = Command::new("cmd");
                cmd.arg("/C").arg(&program).args(&lead_args).args(&entry[1..]);
            } else {
                cmd = Command::new(&program);
                cmd.args(&lead_args).args(&entry[1..]);
            }
            // The host is a GUI-subsystem app with no console; without
            // CREATE_NO_WINDOW every console plugin (python, cmd, ...)
            // would flash a black window on each playback event.
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(not(target_os = "windows"))]
        {
            cmd = Command::new(&program);
            cmd.args(&lead_args).args(&entry[1..]);
        }
        match cmd
            .current_dir(&plugin.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => return Ok(child),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => last_err = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound)))
}

fn resolve_program(program: &str, dir: &Path) -> PathBuf {
    let p = Path::new(program);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    let in_dir = dir.join(p);
    if program.contains('/') || program.contains('\\') || in_dir.is_file() {
        in_dir
    } else {
        p.to_path_buf() // PATH lookup (e.g. "python3")
    }
}

/// Send one line to a plugin and optionally read one response line, with a
/// hard timeout. The child is always reaped; on timeout it is killed.
fn invoke(plugin: &DiscoveredPlugin, line: &str, timeout: Duration, want_reply: bool) -> Option<String> {
    let mut child = spawn_plugin(plugin).ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "{line}");
        // Dropping stdin closes it: plugins read one line / EOF.
    }
    let stdout = child.stdout.take();
    let (tx, rx) = mpsc::channel::<Option<String>>();
    std::thread::spawn(move || {
        let reply = stdout.and_then(|out| {
            let mut reader = BufReader::new(out.take(MAX_RESPONSE_BYTES as u64 + 1));
            let mut buf = String::new();
            match reader.read_line(&mut buf) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(buf),
            }
        });
        let _ = tx.send(reply);
    });
    let reply = if want_reply {
        rx.recv_timeout(timeout).ok().flatten()
    } else {
        // Events: still bound the child's lifetime so a hung plugin does
        // not accumulate processes on every track change.
        let _ = rx.recv_timeout(timeout);
        None
    };
    match child.try_wait() {
        Ok(Some(_)) => {}
        _ => {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    reply
}

/// Fire a playback event at every enabled `events` plugin. Runs on
/// background threads; never blocks playback.
pub fn notify_event(plugins: &[DiscoveredPlugin], enabled: &[String], event: &str, track: &TrackInfo) {
    let line = event_line(event, track);
    for plugin in plugins
        .iter()
        .filter(|p| enabled.contains(&p.manifest.id) && p.manifest.has(Capability::Events))
    {
        let plugin = plugin.clone();
        let line = line.clone();
        std::thread::spawn(move || {
            invoke(&plugin, &line, EVENT_TIMEOUT, false);
        });
    }
}

/// Ask enabled `lyrics` plugins in order; first usable answer wins.
/// Blocking — call from a background thread.
pub fn request_lyrics(
    plugins: &[DiscoveredPlugin],
    enabled: &[String],
    track: &TrackInfo,
) -> Option<(String, String)> {
    request_lyrics_with_timeout(plugins, enabled, track, LYRICS_TIMEOUT)
}

fn request_lyrics_with_timeout(
    plugins: &[DiscoveredPlugin],
    enabled: &[String],
    track: &TrackInfo,
    timeout: Duration,
) -> Option<(String, String)> {
    let line = lyrics_request_line(track);
    for plugin in plugins
        .iter()
        .filter(|p| enabled.contains(&p.manifest.id) && p.manifest.has(Capability::Lyrics))
    {
        if let Some(reply) = invoke(plugin, &line, timeout, true) {
            if let Some(text) = parse_lyrics_response(&reply) {
                return Some((plugin.manifest.id.clone(), text));
            }
        }
    }
    None
}


/// Metadata a plugin suggests for a track. Only empty host fields are
/// filled; values are display-only and never written back to the file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MetadataPatch {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub year: Option<u32>,
    pub genre: Option<String>,
}

impl MetadataPatch {
    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.artist.is_none() && self.album.is_none()
            && self.year.is_none() && self.genre.is_none()
    }
}

fn clean_field(v: &serde_json::Value, key: &str) -> Option<String> {
    let text = v.get(key)?.as_str()?.trim();
    if text.is_empty() || text.len() > 512 { None } else { Some(text.to_string()) }
}

pub fn metadata_request_line(track: &TrackInfo) -> String {
    serde_json::json!({"type": "request", "protocol": PROTOCOL_VERSION, "id": 1,
        "method": "metadata", "track": track}).to_string()
}

pub fn parse_metadata_response(line: &str) -> Option<MetadataPatch> {
    if line.len() > MAX_RESPONSE_BYTES { return None; }
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let r = v.get("result")?;
    if r.is_null() { return None; }
    let year = r.get("year").and_then(|y| y.as_u64())
        .filter(|y| (1900..=2100).contains(y)).map(|y| y as u32);
    let patch = MetadataPatch {
        title: clean_field(r, "title"),
        artist: clean_field(r, "artist"),
        album: clean_field(r, "album"),
        year,
        genre: clean_field(r, "genre"),
    };
    if patch.is_empty() { None } else { Some(patch) }
}

/// Ask enabled `metadata` plugins in order; first usable patch wins.
/// Blocking — call from a background thread.
pub fn request_metadata(
    plugins: &[DiscoveredPlugin], enabled: &[String], track: &TrackInfo,
) -> Option<(String, MetadataPatch)> {
    let line = metadata_request_line(track);
    for plugin in plugins.iter()
        .filter(|p| enabled.contains(&p.manifest.id) && p.manifest.has(Capability::Metadata))
    {
        if let Some(reply) = invoke(plugin, &line, REQUEST_TIMEOUT, true) {
            if let Some(patch) = parse_metadata_response(&reply) {
                return Some((plugin.manifest.id.clone(), patch));
            }
        }
    }
    None
}

/// Scrobble threshold: played at least half the track or 4 minutes,
/// whichever comes first; tracks under 30s never scrobble.
pub fn scrobble_due(position_secs: f64, duration_secs: f64) -> bool {
    duration_secs > 30.0 && position_secs >= (duration_secs * 0.5).min(240.0)
}

pub fn scrobble_line(track: &TrackInfo, played_secs: f64) -> String {
    serde_json::json!({"type": "event", "protocol": PROTOCOL_VERSION,
        "event": "scrobble", "track": track, "played_secs": played_secs}).to_string()
}

/// Notify enabled `scrobble` plugins that a track was played enough.
pub fn notify_scrobble(plugins: &[DiscoveredPlugin], enabled: &[String], track: &TrackInfo, played_secs: f64) {
    let line = scrobble_line(track, played_secs);
    for plugin in plugins.iter()
        .filter(|p| enabled.contains(&p.manifest.id) && p.manifest.has(Capability::Scrobble))
    {
        let plugin = plugin.clone();
        let line = line.clone();
        std::thread::spawn(move || { invoke(&plugin, &line, EVENT_TIMEOUT, false); });
    }
}

/// One EQ preset offered by a plugin: five band gains + preamp, in dB.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginEqPreset {
    pub plugin_id: String,
    pub name: String,
    pub bands: [f32; 5],
    pub preamp: f32,
}

pub fn eq_presets_request_line() -> String {
    serde_json::json!({"type": "request", "protocol": PROTOCOL_VERSION, "id": 1,
        "method": "eq_presets"}).to_string()
}

/// Parse an `eq_presets` response. Gains are clamped to ±12 dB; malformed
/// entries are dropped, never fatal. At most 32 presets per plugin.
pub fn parse_eq_presets_response(line: &str, plugin_id: &str) -> Vec<PluginEqPreset> {
    if line.len() > MAX_RESPONSE_BYTES { return Vec::new(); }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { return Vec::new() };
    let Some(items) = v.get("result").and_then(|r| r.get("presets")).and_then(|p| p.as_array())
    else { return Vec::new() };
    let mut out = Vec::new();
    for item in items.iter().take(32) {
        let Some(name) = clean_field(item, "name") else { continue };
        let Some(raw) = item.get("bands").and_then(|b| b.as_array()) else { continue };
        if raw.len() != 5 { continue; }
        let mut bands = [0f32; 5];
        let mut ok = true;
        for (i, b) in raw.iter().enumerate() {
            match b.as_f64() {
                Some(g) if g.is_finite() => bands[i] = (g as f32).clamp(-12.0, 12.0),
                _ => { ok = false; break; }
            }
        }
        if !ok { continue; }
        let preamp = item.get("preamp").and_then(|p| p.as_f64())
            .filter(|g| g.is_finite()).map(|g| (g as f32).clamp(-12.0, 12.0)).unwrap_or(0.0);
        out.push(PluginEqPreset { plugin_id: plugin_id.to_string(), name, bands, preamp });
    }
    out
}

/// Collect presets from every enabled `eq-preset` plugin.
/// Blocking — call from a background thread.
pub fn request_eq_presets(plugins: &[DiscoveredPlugin], enabled: &[String]) -> Vec<PluginEqPreset> {
    let line = eq_presets_request_line();
    let mut out = Vec::new();
    for plugin in plugins.iter()
        .filter(|p| enabled.contains(&p.manifest.id) && p.manifest.has(Capability::EqPreset))
    {
        if let Some(reply) = invoke(plugin, &line, REQUEST_TIMEOUT, true) {
            out.extend(parse_eq_presets_response(&reply, &plugin.manifest.id));
        }
    }
    out
}


/// One theme offered by a plugin. Colors are validated `#RRGGBB` hex;
/// missing colors fall back to the built-in palette.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginTheme {
    pub plugin_id: String,
    pub name: String,
    pub dark: Option<bool>,
    pub accent: Option<u32>,
    pub accent_hover: Option<u32>,
    pub bg: Option<u32>,
    pub surface: Option<u32>,
    pub text: Option<u32>,
    pub text_secondary: Option<u32>,
}

pub fn parse_hex_color(s: &str) -> Option<u32> {
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) { return None; }
    u32::from_str_radix(hex, 16).ok()
}

fn color_field(v: &serde_json::Value, key: &str) -> Option<u32> {
    v.get(key).and_then(|c| c.as_str()).and_then(parse_hex_color)
}

pub fn themes_request_line() -> String {
    serde_json::json!({"type": "request", "protocol": PROTOCOL_VERSION, "id": 1,
        "method": "themes"}).to_string()
}

pub fn parse_themes_response(line: &str, plugin_id: &str) -> Vec<PluginTheme> {
    if line.len() > MAX_RESPONSE_BYTES { return Vec::new(); }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { return Vec::new() };
    let Some(items) = v.get("result").and_then(|r| r.get("themes")).and_then(|t| t.as_array())
    else { return Vec::new() };
    let mut out = Vec::new();
    for item in items.iter().take(16) {
        let Some(name) = clean_field(item, "name") else { continue };
        let colors = item.get("colors").cloned().unwrap_or(serde_json::Value::Null);
        let theme = PluginTheme {
            plugin_id: plugin_id.to_string(), name,
            dark: item.get("dark").and_then(|d| d.as_bool()),
            accent: color_field(&colors, "accent"),
            accent_hover: color_field(&colors, "accent_hover"),
            bg: color_field(&colors, "bg"),
            surface: color_field(&colors, "surface"),
            text: color_field(&colors, "text"),
            text_secondary: color_field(&colors, "text_secondary"),
        };
        // A theme with no usable color at all is a no-op; drop it.
        if theme.accent.is_none() && theme.bg.is_none() && theme.surface.is_none()
            && theme.text.is_none() { continue; }
        out.push(theme);
    }
    out
}

pub fn request_themes(plugins: &[DiscoveredPlugin], enabled: &[String]) -> Vec<PluginTheme> {
    let line = themes_request_line();
    let mut out = Vec::new();
    for plugin in plugins.iter()
        .filter(|p| enabled.contains(&p.manifest.id) && p.manifest.has(Capability::Theme))
    {
        if let Some(reply) = invoke(plugin, &line, REQUEST_TIMEOUT, true) {
            out.extend(parse_themes_response(&reply, &plugin.manifest.id));
        }
    }
    out
}

/// Extra text/tags shown under the artist on the Now Playing page.
#[derive(Clone, Debug, PartialEq)]
pub struct NowPlayingInfo {
    pub plugin_id: String,
    pub text: String,
    pub tags: Vec<String>,
}

pub fn now_playing_info_request_line(track: &TrackInfo) -> String {
    serde_json::json!({"type": "request", "protocol": PROTOCOL_VERSION, "id": 1,
        "method": "now_playing_info", "track": track}).to_string()
}

pub fn parse_now_playing_info_response(line: &str, plugin_id: &str) -> Option<NowPlayingInfo> {
    if line.len() > MAX_RESPONSE_BYTES { return None; }
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let r = v.get("result")?;
    if r.is_null() { return None; }
    let text = clean_field(r, "text").unwrap_or_default();
    let text: String = text.chars().take(200).collect();
    let tags: Vec<String> = r.get("tags").and_then(|t| t.as_array())
        .map(|items| items.iter().take(6)
            .filter_map(|t| t.as_str())
            .map(|t| t.trim().chars().take(24).collect::<String>())
            .filter(|t| !t.is_empty())
            .collect())
        .unwrap_or_default();
    if text.is_empty() && tags.is_empty() { return None; }
    Some(NowPlayingInfo { plugin_id: plugin_id.to_string(), text, tags })
}

pub fn request_now_playing_info(
    plugins: &[DiscoveredPlugin], enabled: &[String], track: &TrackInfo,
) -> Option<NowPlayingInfo> {
    let line = now_playing_info_request_line(track);
    for plugin in plugins.iter()
        .filter(|p| enabled.contains(&p.manifest.id) && p.manifest.has(Capability::NowPlayingInfo))
    {
        if let Some(reply) = invoke(plugin, &line, REQUEST_TIMEOUT, true) {
            if let Some(info) = parse_now_playing_info_response(&reply, &plugin.manifest.id) {
                return Some(info);
            }
        }
    }
    None
}

pub fn badge_request_line(track: Option<&TrackInfo>) -> String {
    serde_json::json!({"type": "request", "protocol": PROTOCOL_VERSION, "id": 1,
        "method": "badge", "track": track}).to_string()
}

pub fn parse_badge_response(line: &str) -> Option<String> {
    if line.len() > MAX_RESPONSE_BYTES { return None; }
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let text = clean_field(v.get("result")?, "text")?;
    let text: String = text.chars().take(24).collect();
    if text.trim().is_empty() { None } else { Some(text) }
}

/// First enabled badge plugin with a usable answer wins.
pub fn request_badge(
    plugins: &[DiscoveredPlugin], enabled: &[String], track: Option<&TrackInfo>,
) -> Option<String> {
    let line = badge_request_line(track);
    for plugin in plugins.iter()
        .filter(|p| enabled.contains(&p.manifest.id) && p.manifest.has(Capability::Badge))
    {
        if let Some(reply) = invoke(plugin, &line, REQUEST_TIMEOUT, true) {
            if let Some(text) = parse_badge_response(&reply) {
                return Some(text);
            }
        }
    }
    None
}

/// Toggle one id in the enabled list (pure, so persistence is testable).
pub fn set_enabled(enabled: &mut Vec<String>, id: &str, on: bool) {
    if on {
        if !enabled.iter().any(|e| e == id) {
            enabled.push(id.to_string());
        }
    } else {
        enabled.retain(|e| e != id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_json(entry: &str, caps: &str) -> String {
        format!(
            r#"{{"id":"demo","name":"Demo","version":"1.0","author":"Lin","entry":{entry},"capabilities":{caps}}}"#
        )
    }

    #[test]
    fn manifest_parses_and_validates() {
        let m = Manifest::parse(&manifest_json(r#"["python3","main.py"]"#, r#"["events","lyrics"]"#)).unwrap();
        assert!(m.has(Capability::Events) && m.has(Capability::Lyrics));
        assert!(Manifest::parse(&manifest_json(r#""python3 main.py""#, r#"["events"]"#)).is_err());
        assert!(Manifest::parse(&manifest_json(r#"[]"#, r#"["events"]"#)).is_err());
        assert!(Manifest::parse(&manifest_json(r#"["x"]"#, r#"["teleport"]"#)).is_err());
        assert!(Manifest::parse(&manifest_json(r#"["x"]"#, r#"[]"#)).is_err());
        assert!(Manifest::parse(r#"{"id":"bad id!","name":"x","entry":["x"],"capabilities":["events"]}"#).is_err());
        assert!(Manifest::parse("not json").is_err());
    }

    #[test]
    fn protocol_lines_and_response() {
        let track = TrackInfo {
            title: "Song".into(), artist: "A".into(), album: "B".into(),
            album_artist: "A".into(), duration_secs: 200.0, year: None, genre: String::new(),
            path: "/m/s.flac".into(), format: "FLAC".into(),
        };
        let ev: serde_json::Value = serde_json::from_str(&event_line("track_changed", &track)).unwrap();
        assert_eq!(ev["event"], "track_changed");
        assert_eq!(ev["track"]["title"], "Song");
        let req: serde_json::Value = serde_json::from_str(&lyrics_request_line(&track)).unwrap();
        assert_eq!(req["method"], "lyrics");
        assert_eq!(
            parse_lyrics_response(r#"{"id":1,"result":{"lyrics":"[00:01]hi"}}"#).as_deref(),
            Some("[00:01]hi")
        );
        assert_eq!(parse_lyrics_response(r#"{"id":1,"result":null}"#), None);
        assert_eq!(parse_lyrics_response("garbage"), None);
        assert_eq!(parse_lyrics_response(&"x".repeat(MAX_RESPONSE_BYTES + 1)), None);
    }

    #[test]
    fn interpreter_candidates_fallback() {
        // Non-python entries are never rewritten.
        assert_eq!(interpreter_candidates("sh"), vec![("sh".to_string(), vec![])]);
        assert_eq!(
            interpreter_candidates("./python3"),
            vec![("./python3".to_string(), vec![])]
        );
        #[cfg(target_os = "windows")]
        {
            let names: Vec<String> = interpreter_candidates("python3")
                .into_iter()
                .map(|(n, _)| n)
                .collect();
            assert_eq!(names, vec!["python", "py", "python3"]);
        }
        #[cfg(not(target_os = "windows"))]
        assert_eq!(
            interpreter_candidates("python3"),
            vec![("python3".to_string(), vec![])]
        );
    }

    #[test]
    fn enabled_toggle_is_idempotent() {
        let mut enabled = vec!["a".to_string()];
        set_enabled(&mut enabled, "a", true);
        set_enabled(&mut enabled, "b", true);
        assert_eq!(enabled, vec!["a", "b"]);
        set_enabled(&mut enabled, "a", false);
        assert_eq!(enabled, vec!["b"]);
        let text = serde_json::to_string(&enabled).unwrap();
        let back: Vec<String> = serde_json::from_str(&text).unwrap();
        assert_eq!(back, enabled);
    }

    fn temp_plugin(name: &str, manifest: &str, script: Option<(&str, &str)>) -> PathBuf {
        let root = std::env::temp_dir().join(format!("groove-plugin-test-{}-{name}", std::process::id()));
        let dir = root.join("plug");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MANIFEST_NAME), manifest).unwrap();
        if let Some((file, body)) = script {
            std::fs::write(dir.join(file), body).unwrap();
        }
        root
    }

    #[test]
    fn discovery_skips_bad_manifest() {
        let root = temp_plugin("bad", "{broken", None);
        let good = root.join("good");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join(MANIFEST_NAME), manifest_json(r#"["x"]"#, r#"["events"]"#)).unwrap();
        let found = discover(&[root.to_string_lossy().to_string()], Path::new("/nonexistent-groove"));
        assert_eq!(found.plugins.len(), 1);
        assert_eq!(found.errors.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn lyrics_plugin_roundtrip_and_timeout_isolation() {
        let root = temp_plugin(
            "lyrics",
            &manifest_json(r#"["sh","plug.sh"]"#, r#"["lyrics"]"#),
            Some(("plug.sh", "read line\nprintf '%s\\n' '{\"id\":1,\"result\":{\"lyrics\":\"[00:01.00]hello\"}}'\n")),
        );
        let found = discover(&[root.to_string_lossy().to_string()], Path::new("/nonexistent-groove"));
        let track = TrackInfo {
            title: "S".into(), artist: "A".into(), album: String::new(),
            album_artist: String::new(), duration_secs: 1.0, year: None, genre: String::new(),
            path: String::new(), format: String::new(),
        };
        assert!(request_lyrics(&found.plugins, &[], &track).is_none());
        let (id, text) = request_lyrics(&found.plugins, &["demo".into()], &track).unwrap();
        assert_eq!(id, "demo");
        assert!(text.contains("hello"));
        let _ = std::fs::remove_dir_all(&root);

        let root = temp_plugin(
            "hang",
            &manifest_json(r#"["sh","plug.sh"]"#, r#"["lyrics"]"#),
            Some(("plug.sh", "sleep 30\n")),
        );
        let found = discover(&[root.to_string_lossy().to_string()], Path::new("/nonexistent-groove"));
        let start = std::time::Instant::now();
        let none = request_lyrics_with_timeout(
            &found.plugins, &["demo".into()], &track, Duration::from_millis(300));
        assert!(none.is_none());
        assert!(start.elapsed() < Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn new_capabilities_parse_and_protocol_version() {
        let m = Manifest::parse(&manifest_json(r#"["x"]"#,
            r#"["metadata","scrobble","eq-preset","theme","now-playing-info","badge"]"#)).unwrap();
        assert_eq!(m.protocol_version, 1); // absent = legacy v1
        assert!(m.has(Capability::Metadata) && m.has(Capability::Theme) && m.has(Capability::Badge));
        assert!(Manifest::parse(r#"{"protocol_version":99,"id":"d","name":"x","entry":["x"],"capabilities":["events"]}"#).is_err());
        let track = TrackInfo { title: "S".into(), artist: String::new(), album: String::new(),
            album_artist: String::new(), duration_secs: 200.0, year: None,
            genre: String::new(), path: "/m/s.flac".into(), format: "FLAC".into() };
        let req: serde_json::Value = serde_json::from_str(&metadata_request_line(&track)).unwrap();
        assert_eq!(req["protocol"], 1);
        assert_eq!(req["method"], "metadata");
    }

    #[test]
    fn metadata_and_scrobble_logic() {
        let patch = parse_metadata_response(
            r#"{"id":1,"result":{"artist":" A ","album":"B","year":2020,"genre":"Rock","title":""}}"#).unwrap();
        assert_eq!(patch.artist.as_deref(), Some("A"));
        assert_eq!(patch.year, Some(2020));
        assert!(patch.title.is_none());
        assert!(parse_metadata_response(r#"{"id":1,"result":null}"#).is_none());
        assert!(parse_metadata_response(r#"{"id":1,"result":{"year":1200}}"#).is_none());
        assert!(parse_metadata_response("garbage").is_none());
        assert!(!scrobble_due(10.0, 200.0));
        assert!(scrobble_due(100.0, 200.0));
        assert!(scrobble_due(240.0, 3600.0));
        assert!(!scrobble_due(20.0, 25.0));
        let line: serde_json::Value = serde_json::from_str(&scrobble_line(
            &TrackInfo { title: "S".into(), artist: "A".into(), album: String::new(),
                album_artist: String::new(), duration_secs: 200.0, year: None,
                genre: String::new(), path: String::new(), format: String::new() }, 100.0)).unwrap();
        assert_eq!(line["event"], "scrobble");
        assert_eq!(line["played_secs"], 100.0);
    }

    #[test]
    fn eq_preset_and_theme_parsing_clamps_and_validates() {
        let presets = parse_eq_presets_response(
            r#"{"id":1,"result":{"presets":[
                {"name":"Bass","bands":[99,-99,0,3,0],"preamp":-99},
                {"name":"Bad","bands":[1,2]},
                {"name":"","bands":[0,0,0,0,0]}]}}"#, "demo");
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].bands, [12.0, -12.0, 0.0, 3.0, 0.0]);
        assert_eq!(presets[0].preamp, -12.0);
        assert!(parse_eq_presets_response("garbage", "demo").is_empty());

        assert_eq!(parse_hex_color("#0078d7"), Some(0x0078d7));
        assert_eq!(parse_hex_color("0078d7"), None);
        assert_eq!(parse_hex_color("#xyz123"), None);
        let themes = parse_themes_response(
            r##"{"id":1,"result":{"themes":[
                {"name":"Night","dark":true,"colors":{"accent":"#ff8800","bg":"#101018","text":"bad"}},
                {"name":"Empty","colors":{"accent":"nope"}}]}}"##, "demo");
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].accent, Some(0xff8800));
        assert!(themes[0].text.is_none());
        assert_eq!(themes[0].dark, Some(true));
    }

    #[test]
    fn np_info_and_badge_limits() {
        let info = parse_now_playing_info_response(
            &format!(r#"{{"id":1,"result":{{"text":"{}","tags":["a","b","c","d","e","f","g"]}}}}"#,
                "x".repeat(300)), "demo").unwrap();
        assert_eq!(info.text.chars().count(), 200);
        assert_eq!(info.tags.len(), 6);
        assert!(parse_now_playing_info_response(r#"{"id":1,"result":null}"#, "demo").is_none());
        assert!(parse_now_playing_info_response(r#"{"id":1,"result":{}}"#, "demo").is_none());
        let badge = parse_badge_response(
            &format!(r#"{{"id":1,"result":{{"text":"{}"}}}}"#, "y".repeat(40))).unwrap();
        assert_eq!(badge.chars().count(), 24);
        assert!(parse_badge_response(r#"{"id":1,"result":{"text":"  "}}"#).is_none());
    }
}
