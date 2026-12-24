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
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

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

/// Most recent plugin failure as "<plugin id>: <reason>", shown in
/// Settings > Debug. Plugin calls happen on background threads, so the
/// record lives in a global instead of being threaded back through every
/// request helper. Also appended to a log file next to the startup log.
static LAST_FAILURE: Mutex<Option<String>> = Mutex::new(None);

pub fn last_failure() -> Option<String> {
    LAST_FAILURE.lock().unwrap().clone()
}

pub fn failure_log_path() -> PathBuf {
    std::env::temp_dir().join("groove-rs-plugin.log")
}

fn record_failure(plugin_id: &str, reason: &str) {
    let line = format!("{plugin_id}: {reason}").replace(['\n', '\r'], " ");
    *LAST_FAILURE.lock().unwrap() = Some(line.clone());
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(failure_log_path())
    {
        let _ = writeln!(f, "{line}");
    }
}

/// A reply line that is not JSON at all is a plugin bug worth surfacing;
/// valid JSON with `result: null` / missing fields is a legitimate
/// "nothing for you" and stays silent. Returns true when usable.
fn check_reply_json(plugin_id: &str, reply: &str) -> bool {
    if serde_json::from_str::<serde_json::Value>(reply.trim()).is_err() {
        record_failure(plugin_id, "回复不是有效 JSON");
        false
    } else {
        true
    }
}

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

fn spawn_candidate(
    plugin: &DiscoveredPlugin,
    name: &str,
    lead_args: &[&str],
) -> std::io::Result<Child> {
    let entry = &plugin.manifest.entry;
    let program = resolve_program(name, &plugin.dir);
    let mut cmd;
    // Windows cannot exec .bat/.cmd directly; route those through cmd.exe
    // with the script as a single argument (still no shell concatenation
    // of plugin-controlled strings beyond argv).
    #[cfg(target_os = "windows")]
    {
        let lower = program.to_string_lossy().to_lowercase();
        if lower.ends_with(".bat") || lower.ends_with(".cmd") {
            cmd = Command::new("cmd");
            cmd.arg("/C").arg(&program).args(lead_args).args(&entry[1..]);
        } else {
            cmd = Command::new(&program);
            cmd.args(lead_args).args(&entry[1..]);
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
        cmd.args(lead_args).args(&entry[1..]);
    }
    cmd.current_dir(&plugin.dir)
        // Protocol lines are UTF-8 both ways. Without this, Python on
        // Windows decodes stdin with the locale code page (e.g. GBK) and
        // json.loads explodes on non-ASCII track names.
        .env("PYTHONUTF8", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Captured (capped) so failures can show why, and so the Microsoft
        // Store python stub can be told apart from a plugin traceback.
        .stderr(Stdio::piped())
        .spawn()
}

/// Microsoft Store app-execution-alias stub message, e.g. "Python was not
/// found; run without arguments to install from the Microsoft Store...".
fn is_store_stub(stderr: &str) -> bool {
    let s = stderr.to_lowercase();
    s.contains("microsoft store") || s.contains("app execution alias")
}

/// Kill a timed-out plugin and, on Windows, its whole process tree: a
/// plugin that spawned helpers (cmd -> python, a shell script's children)
/// would otherwise leak them on every hang. Unix has no process group set
/// up here, so only the direct child is killed there.
fn kill_process_tree(child: &mut Child) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

enum StdoutOutcome {
    Line(String),
    Empty,
    InvalidUtf8,
    Oversized,
}

/// Outcome of one spawn attempt. `RetryNext` means the interpreter itself
/// looks broken (Store stub / missing) rather than the plugin, so the next
/// candidate interpreter may be tried — requests only, never events, whose
/// side effects must not run twice.
enum Attempt {
    Reply(Option<String>),
    RetryNext(String),
    Failed,
}

fn invoke_once(
    plugin: &DiscoveredPlugin,
    name: &str,
    lead_args: &[&str],
    line: &str,
    timeout: Duration,
    want_reply: bool,
    may_retry: bool,
) -> Attempt {
    let id = &plugin.manifest.id;
    let mut child = match spawn_candidate(plugin, name, lead_args) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && may_retry => {
            return Attempt::RetryNext(format!("启动失败（找不到 {name}）: {e}"));
        }
        Err(e) => {
            record_failure(id, &format!("启动失败: {e}"));
            return Attempt::Failed;
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        // Write on a thread: a plugin that never reads stdin must not block
        // us once the pipe buffer fills. Dropping stdin closes it: plugins
        // read one line / EOF.
        let line = line.to_string();
        std::thread::spawn(move || {
            let _ = writeln!(stdin, "{line}");
        });
    }
    let (out_tx, out_rx) = mpsc::channel::<StdoutOutcome>();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut reader = BufReader::new(out.take(MAX_RESPONSE_BYTES as u64 + 1));
            let mut buf = Vec::new();
            let outcome = match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => StdoutOutcome::Empty,
                Ok(_) if buf.len() > MAX_RESPONSE_BYTES => StdoutOutcome::Oversized,
                Ok(_) => match String::from_utf8(buf) {
                    Ok(s) if s.trim().is_empty() => StdoutOutcome::Empty,
                    Ok(s) => StdoutOutcome::Line(s),
                    Err(_) => StdoutOutcome::InvalidUtf8,
                },
            };
            let _ = out_tx.send(outcome);
            // Drain (bounded) so a chatty plugin cannot block on a full pipe
            // and get itself timeout-killed after answering.
            let _ = std::io::copy(&mut reader.take(4 * 1024 * 1024), &mut std::io::sink());
        });
    }
    let (err_tx, err_rx) = mpsc::channel::<String>();
    if let Some(err) = child.stderr.take() {
        std::thread::spawn(move || {
            // Keep the first 4KB for the failure record, drain the rest so
            // the plugin never blocks writing stderr.
            let mut reader = BufReader::new(err);
            let mut buf = Vec::new();
            let _ = reader.by_ref().take(4096).read_to_end(&mut buf);
            let _ = err_tx.send(String::from_utf8_lossy(&buf).trim().to_string());
            let _ = std::io::copy(&mut reader.take(4 * 1024 * 1024), &mut std::io::sink());
        });
    }

    // Wait for exit, the reply line (requests), or the deadline. Events get
    // their full timeout even if they print something; a request that has
    // already answered does not need to linger.
    let deadline = Instant::now() + timeout;
    let mut reply: Option<StdoutOutcome> = None;
    let mut status = None;
    let mut timed_out = false;
    loop {
        if want_reply && reply.is_none() {
            if let Ok(outcome) = out_rx.try_recv() {
                let answered = matches!(outcome, StdoutOutcome::Line(_));
                reply = Some(outcome);
                if answered {
                    break;
                }
            }
        }
        match child.try_wait() {
            Ok(Some(s)) => {
                status = Some(s);
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
    if status.is_none() {
        // Timed out, or answered but still running: either way it does not
        // get to outlive the call.
        kill_process_tree(&mut child);
    }
    if reply.is_none() {
        // Reader ends at EOF once the child (and its pipe) is gone; the
        // grace bound covers grandchildren still holding stdout open.
        reply = out_rx.recv_timeout(Duration::from_millis(500)).ok();
    }
    let stderr = err_rx
        .recv_timeout(Duration::from_millis(200))
        .unwrap_or_default();

    if timed_out {
        record_failure(id, &format!("超时（{} 秒）已强杀", timeout.as_secs()));
        return Attempt::Failed;
    }
    match reply {
        Some(StdoutOutcome::Line(text)) => {
            // A request that answered is usable even if it then exits
            // nonzero; an event handler that crashed is a failure even if
            // it printed something on the way down.
            if !want_reply {
                if let Some(s) = status {
                    if !s.success() {
                        let code = s
                            .code()
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "信号终止".into());
                        record_failure(id, &format!("退出码非零（{code}）"));
                    }
                }
            }
            Attempt::Reply(Some(text))
        }
        Some(StdoutOutcome::InvalidUtf8) => {
            record_failure(id, "stdout 不是 UTF-8（协议要求 UTF-8）");
            Attempt::Failed
        }
        Some(StdoutOutcome::Oversized) => {
            record_failure(id, "回复超过 256KB 上限，已丢弃");
            Attempt::Failed
        }
        _ => {
            // No usable stdout. Exit 0 with no output is a legitimate
            // "no result" for requests and normal for events.
            match status {
                Some(s) if !s.success() => {
                    let code = s
                        .code()
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "信号终止".into());
                    let reason = if stderr.is_empty() {
                        format!("退出码非零（{code}）且无输出")
                    } else {
                        let snippet: String = stderr.chars().take(200).collect();
                        format!("退出码非零（{code}）: {snippet}")
                    };
                    // Retry the next interpreter only when this looks like a
                    // broken interpreter, not a plugin error: a plugin crash
                    // leaves a traceback on stderr, the Store stub leaves its
                    // own recognisable message (or nothing).
                    if may_retry && want_reply && (stderr.is_empty() || is_store_stub(&stderr)) {
                        Attempt::RetryNext(reason)
                    } else {
                        record_failure(id, &reason);
                        Attempt::Failed
                    }
                }
                _ => Attempt::Reply(None),
            }
        }
    }
}

/// Send one line to a plugin and optionally read one response line, with a
/// hard timeout. The child is always reaped; on timeout it is killed.
/// Bare `python`/`python3` entries on Windows fall through the interpreter
/// candidates when one turns out to be missing or the Store stub.
fn invoke(plugin: &DiscoveredPlugin, line: &str, timeout: Duration, want_reply: bool) -> Option<String> {
    let candidates = interpreter_candidates(&plugin.manifest.entry[0]);
    let last = candidates.len() - 1;
    for (i, (name, lead_args)) in candidates.iter().enumerate() {
        match invoke_once(plugin, name, lead_args, line, timeout, want_reply, i < last) {
            Attempt::Reply(reply) => return reply,
            Attempt::Failed => return None,
            Attempt::RetryNext(reason) => {
                if i == last {
                    record_failure(&plugin.manifest.id, &reason);
                    return None;
                }
            }
        }
    }
    None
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
            if check_reply_json(&plugin.manifest.id, &reply) {
            if let Some(text) = parse_lyrics_response(&reply) {
                return Some((plugin.manifest.id.clone(), text));
            }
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
            if check_reply_json(&plugin.manifest.id, &reply) {
                if let Some(patch) = parse_metadata_response(&reply) {
                    return Some((plugin.manifest.id.clone(), patch));
                }
            }
        }
    }
    None
}

/// Scrobble threshold: actually listened to at least half the track or
/// 4 minutes, whichever comes first; tracks under 30s never scrobble.
/// `listened_secs` is accumulated real playing time — seeking forward
/// must not count, so this is deliberately not the playback position.
pub fn scrobble_due(listened_secs: f64, duration_secs: f64) -> bool {
    duration_secs > 30.0 && listened_secs >= (duration_secs * 0.5).min(240.0)
}

/// How much of the elapsed wall-clock time between two playback polls
/// counts as listening. Paused time counts nothing; a long gap (system
/// sleep, debugger, stalled UI) is capped so it cannot fake a listen.
pub fn listened_delta(elapsed: Duration, playing: bool) -> f64 {
    if !playing {
        return 0.0;
    }
    elapsed.as_secs_f64().clamp(0.0, 1.0)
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
            if check_reply_json(&plugin.manifest.id, &reply) {
                out.extend(parse_eq_presets_response(&reply, &plugin.manifest.id));
            }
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
            if check_reply_json(&plugin.manifest.id, &reply) {
                out.extend(parse_themes_response(&reply, &plugin.manifest.id));
            }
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
            if check_reply_json(&plugin.manifest.id, &reply) {
                if let Some(info) = parse_now_playing_info_response(&reply, &plugin.manifest.id) {
                    return Some(info);
                }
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

/// First enabled badge plugin with a usable answer wins. Returns
/// (plugin_id, text) so the host can clear exactly this plugin's badge
/// when it is disabled, instead of leaving a stale badge behind.
pub fn request_badge(
    plugins: &[DiscoveredPlugin], enabled: &[String], track: Option<&TrackInfo>,
) -> Option<(String, String)> {
    let line = badge_request_line(track);
    for plugin in plugins.iter()
        .filter(|p| enabled.contains(&p.manifest.id) && p.manifest.has(Capability::Badge))
    {
        if let Some(reply) = invoke(plugin, &line, REQUEST_TIMEOUT, true) {
            if check_reply_json(&plugin.manifest.id, &reply) {
                if let Some(text) = parse_badge_response(&reply) {
                    return Some((plugin.manifest.id.clone(), text));
                }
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

    #[cfg(unix)]
    #[test]
    fn plugin_failures_are_recorded_not_silent() {
        // Unique id per run: assertions read the append-only failure log,
        // which parallel tests also write to.
        let pid = std::process::id();
        let track = TrackInfo {
            title: "S".into(), artist: "A".into(), album: String::new(),
            album_artist: String::new(), duration_secs: 200.0, year: None,
            genre: String::new(), path: String::new(), format: String::new(),
        };
        let cases: [(&str, &str, &str); 3] = [
            ("badjson", "printf '%s\\n' 'not json'\n", "回复不是有效 JSON"),
            ("nonzero", "echo boom >&2\nexit 3\n", "退出码非零（3）: boom"),
            ("badutf8", "printf '\\377\\n'\n", "stdout 不是 UTF-8"),
        ];
        for (name, script, reason) in cases {
            let id = format!("fail-{name}-{pid}");
            let manifest = format!(
                r#"{{"id":"{id}","name":"F","entry":["sh","plug.sh"],"capabilities":["lyrics","badge"]}}"#);
            let root = temp_plugin(&format!("fail-{name}"), &manifest, Some(("plug.sh", script)));
            let found = discover(&[root.to_string_lossy().to_string()], Path::new("/nonexistent-groove"));
            assert!(request_lyrics(&found.plugins, &[id.clone()], &track).is_none());
            let log = std::fs::read_to_string(failure_log_path()).unwrap_or_default();
            assert!(log.contains(&format!("{id}: {reason}")), "missing {id}: {reason} in log");
            let _ = std::fs::remove_dir_all(&root);
        }
        // Badge answers carry the plugin id so the host can clear by id.
        let id = format!("badge-ok-{pid}");
        let manifest = format!(
            r#"{{"id":"{id}","name":"B","entry":["sh","plug.sh"],"capabilities":["badge"]}}"#);
        let root = temp_plugin("badge-ok", &manifest,
            Some(("plug.sh", "read line\nprintf '%s\\n' '{\"id\":1,\"result\":{\"text\":\"Hi\"}}'\n")));
        let found = discover(&[root.to_string_lossy().to_string()], Path::new("/nonexistent-groove"));
        assert_eq!(request_badge(&found.plugins, &[id.clone()], Some(&track)),
            Some((id, "Hi".to_string())));
        let _ = std::fs::remove_dir_all(&root);

        assert!(is_store_stub("Python was not found; install from the Microsoft Store"));
        assert!(!is_store_stub("Traceback (most recent call last)"));
        assert_eq!(listened_delta(Duration::from_millis(200), true), 0.2);
        assert_eq!(listened_delta(Duration::from_millis(200), false), 0.0);
        assert_eq!(listened_delta(Duration::from_secs(3600), true), 1.0);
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
