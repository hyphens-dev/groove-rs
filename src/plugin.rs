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

/// What a plugin declares it can do in its manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    /// Receive playback events (track_changed / paused / resumed).
    Events,
    /// Answer `lyrics` requests for tracks without local lyrics.
    Lyrics,
}

impl Capability {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "events" => Some(Self::Events),
            "lyrics" => Some(Self::Lyrics),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Events => "播放事件",
            Self::Lyrics => "歌词提供",
        }
    }
}

/// Parsed, validated `plugin.json`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Manifest {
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
        if self.capabilities.is_empty() {
            return Err("capabilities 至少声明一项（events / lyrics）".into());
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
            path: t.path.to_string_lossy().to_string(),
            format: t.format.clone(),
        }
    }
}

/// Build the event line sent to `events` plugins.
pub fn event_line(event: &str, track: &TrackInfo) -> String {
    serde_json::json!({"type": "event", "event": event, "track": track}).to_string()
}

/// Build the lyrics request line.
pub fn lyrics_request_line(track: &TrackInfo) -> String {
    serde_json::json!({"type": "request", "id": 1, "method": "lyrics", "track": track})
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

fn spawn_plugin(plugin: &DiscoveredPlugin) -> std::io::Result<Child> {
    let entry = &plugin.manifest.entry;
    let program = resolve_program(&entry[0], &plugin.dir);
    let mut cmd;
    // Windows cannot exec .bat/.cmd directly; route those through cmd.exe
    // with the script as a single argument (still no shell concatenation
    // of plugin-controlled strings beyond argv).
    #[cfg(target_os = "windows")]
    {
        let lower = program.to_string_lossy().to_lowercase();
        if lower.ends_with(".bat") || lower.ends_with(".cmd") {
            cmd = Command::new("cmd");
            cmd.arg("/C").arg(&program).args(&entry[1..]);
        } else {
            cmd = Command::new(&program);
            cmd.args(&entry[1..]);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        cmd = Command::new(&program);
        cmd.args(&entry[1..]);
    }
    cmd.current_dir(&plugin.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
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
            album_artist: "A".into(), duration_secs: 200.0,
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
            album_artist: String::new(), duration_secs: 1.0,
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
}
