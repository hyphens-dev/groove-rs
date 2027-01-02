//! Persistent, user-editable configuration for Groove.
//!
//! Every piece of UI and behaviour that can be customised lives here so the
//! player can be re-skinned and re-arranged without recompiling. Settings are
//! stored as JSON next to the executable's config dir and saved on change.
//!
//! This module is also the foundation for the plugin system: plugin discovery
//! and per-plugin settings are stored under [`Config::plugins`].

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// Per-user config directory, cross-platform.
///
/// Windows has no `HOME`; use `%APPDATA%\groove-rs`. On Unix prefer
/// `$HOME/.config/groove-rs`, falling back to the OS temp dir.
pub fn config_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(appdata).join("groove-rs");
        }
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from);
    match home {
        Some(h) => h.join(".config").join("groove-rs"),
        None => std::env::temp_dir().join("groove-rs"),
    }
}

fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

/// Theme mode mirroring the original Groove "Mode" setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeModeSetting {
    Light,
    Dark,
    System,
}

impl ThemeModeSetting {
    pub fn label(self) -> &'static str {
        match self {
            ThemeModeSetting::Light => "浅色",
            ThemeModeSetting::Dark => "深色",
            ThemeModeSetting::System => "跟随系统",
        }
    }
    /// Resolve to a concrete dark flag. `System` has no theme API here, so we
    /// default to dark and let the OS accent flow through the Mica backdrop.
    pub fn is_dark(self) -> bool {
        match self {
            ThemeModeSetting::Light => false,
            ThemeModeSetting::Dark => true,
            ThemeModeSetting::System => true,
        }
    }
}

/// Which navigation entries are visible in the sidebar, and in what order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarConfig {
    pub width_expanded: f32,
    pub width_collapsed: f32,
    pub collapsed: bool,
    pub show_home: bool,
    pub show_my_music: bool,
    pub show_radio: bool,
    pub show_browse: bool,
    pub show_playlists: bool,
    pub show_settings: bool,
    /// Show the acrylic gradient wash behind the sidebar (original Groove).
    pub acrylic: bool,
    pub show_user_panel: bool,
}

impl Default for SidebarConfig {
    fn default() -> Self {
        Self {
            width_expanded: 226.,
            width_collapsed: 64.,
            collapsed: false,
            show_home: true,
            show_my_music: true,
            show_radio: true,
            show_browse: true,
            show_playlists: true,
            show_settings: true,
            acrylic: true,
            show_user_panel: true,
        }
    }
}

/// Layout + behaviour of the Now Playing page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NowPlayingConfig {
    /// Centered / lyrics split — kept as a string to stay decoupled from model.
    pub layout: String,
    pub show_blurred_backdrop: bool,
    pub show_lyrics: bool,
    pub show_transport: bool,
    pub show_volume: bool,
    pub show_queue_button: bool,
    pub show_fullscreen_button: bool,
    /// Show plugin-provided extra info under the artist.
    pub show_plugin_info: bool,
}

impl Default for NowPlayingConfig {
    fn default() -> Self {
        Self {
            layout: "centered".into(),
            show_blurred_backdrop: true,
            show_lyrics: true,
            show_transport: true,
            show_volume: true,
            show_queue_button: true,
            show_fullscreen_button: true,
            show_plugin_info: true,
        }
    }
}

/// What the library/browser view shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryConfig {
    pub show_hero: bool,
    pub show_album_grid: bool,
    pub show_song_list: bool,
    pub album_tile_size: f32,
    pub song_row_height: f32,
    pub show_album_column: bool,
    pub show_year_column: bool,
    pub show_cover_in_rows: bool,
    /// Cover colour tints the hero header (original Groove album page).
    pub cover_tinted_header: bool,
}

impl Default for LibraryConfig {
    fn default() -> Self {
        Self {
            show_hero: true,
            show_album_grid: true,
            show_song_list: true,
            album_tile_size: 168.,
            song_row_height: 46.,
            show_album_column: true,
            show_year_column: false,
            show_cover_in_rows: true,
            cover_tinted_header: true,
        }
    }
}

/// Five-band equalizer state, mirroring Groove's Equalizer dialog.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqualizerConfig {
    pub enabled: bool,
    /// Current preset name. See [`EqualizerConfig::PRESETS`].
    pub preset: String,
    /// Gains in dB for LOW, LOW MID, MID, MID HIGH, HIGH.
    pub bands: [f32; 5],
    /// Pre-amplification in dB applied before the filter bank.
    #[serde(default)]
    pub preamp: f32,
}

impl Default for EqualizerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: "Flat".into(),
            bands: [0.; 5],
            preamp: 0.,
        }
    }
}

impl EqualizerConfig {
    /// Every selectable preset. "Custom" is set automatically when a band is
    /// adjusted by hand, so it is not part of the pick list.
    pub const PRESETS: &'static [&'static str] = &[
        "Flat", "Rock", "Pop", "Jazz", "Classical", "Bass Boost", "Treble Boost",
        "Vocal", "Electronic", "Acoustic", "Loudness",
    ];

    /// (five band gains in dB, preamp in dB) for a named preset.
    pub fn preset(name: &str) -> ([f32; 5], f32) {
        match name {
            "Rock" => ([4., 2., -1., 2., 4.], -1.),
            "Pop" => ([-1., 1., 4., 2., -1.], 0.),
            "Jazz" => ([3., 1., 0., 2., 3.], -1.),
            "Classical" => ([3., 1., -1., 1., 3.], -1.),
            "Bass Boost" => ([6., 4., 1., 0., 0.], -3.),
            "Treble Boost" => ([0., 0., 0., 3., 6.], -3.),
            "Vocal" => ([-1., 0., 4., 2., 0.], -1.),
            "Electronic" => ([5., 3., 0., 2., 5.], -2.),
            "Acoustic" => ([2., 1., 1., 2., 2.], 0.),
            "Loudness" => ([6., 3., 0., 3., 6.], -4.),
            _ => ([0.; 5], 0.),
        }
    }

    /// Legacy accessor kept for compatibility with existing call sites.
    pub fn preset_gains(name: &str) -> [f32; 5] { Self::preset(name).0 }
}

/// Per-plugin settings. The plugin manager reads this to decide what to load.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginConfig {
    /// Plugin ids that the user enabled.
    pub enabled: Vec<String>,
    /// Directory scanned for plugin manifests / dynamic libraries.
    pub search_paths: Vec<String>,
}


/// Playback state remembered across restarts, plus library locations.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackConfig {
    pub volume: f32,
    pub shuffle: bool,
    /// "off" / "all" / "one"
    pub repeat: String,
    pub last_track_path: String,
    pub last_position_secs: f64,
    /// Music folders to scan when no folder is passed on the command line.
    pub library_dirs: Vec<String>,
    /// Show Hi-Res / FLAC style quality badges in lists and the player bar.
    pub show_quality_badges: bool,
    /// Restore last track/position/shuffle/repeat/volume on startup.
    pub remember_playback: bool,
}

impl Default for PlaybackConfig {
    fn default() -> Self {
        Self {
            volume: 0.7,
            shuffle: false,
            repeat: "all".into(),
            last_track_path: String::new(),
            last_position_secs: 0.0,
            library_dirs: Vec::new(),
            show_quality_badges: true,
            remember_playback: true,
        }
    }
}

/// A user-defined playlist. Tracks are stored by file path rather than by
/// library index so playlists survive rescans, reordering and added folders.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistConfig {
    pub name: String,
    pub track_paths: Vec<String>,
}

/// Top-level persistent configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub mode: ThemeModeSetting,
    pub accent_index: usize,
    /// Selected plugin theme as "<plugin_id>:<name>", empty = built-in.
    pub plugin_theme: String,
    pub control_scale: f32,
    pub sidebar: SidebarConfig,
    pub now_playing: NowPlayingConfig,
    pub library: LibraryConfig,
    pub equalizer: EqualizerConfig,
    pub plugins: PluginConfig,
    /// Show the peek/queue drawer button in the player bar.
    pub show_queue: bool,
    /// Remember the last mini-player style ("cover", "minimal", "square", "floating").
    pub mini_style: String,
    pub playback: PlaybackConfig,
    /// User-created playlists, persisted with the rest of the config.
    pub playlists: Vec<PlaylistConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: ThemeModeSetting::Dark,
            accent_index: 0,
            plugin_theme: String::new(),
            control_scale: 1.0,
            sidebar: SidebarConfig::default(),
            now_playing: NowPlayingConfig::default(),
            library: LibraryConfig::default(),
            equalizer: EqualizerConfig::default(),
            plugins: PluginConfig::default(),
            show_queue: true,
            mini_style: "cover".into(),
            playback: PlaybackConfig::default(),
            playlists: Vec::new(),
        }
    }
}

impl Config {
    /// Load from disk. Missing fields fall back to defaults individually
    /// (serde container defaults), so an older config never loses every
    /// setting just because a newer field is absent. A corrupt file is
    /// backed up to `config.json.bak` instead of being silently overwritten.
    pub fn load() -> Self {
        let path = config_path();
        let mut cfg = match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Self>(&text) {
                Ok(cfg) => cfg,
                Err(_) => {
                    let _ = fs::copy(&path, path.with_extension("json.bak"));
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        };
        cfg.sanitize();
        cfg
    }

    /// Clamp hand-edited / stale numeric values into safe ranges so a bad
    /// config value can never break layout or the audio path.
    pub fn sanitize(&mut self) {
        fn clamp(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
            if v.is_finite() { v.clamp(lo, hi) } else { fallback }
        }
        self.accent_index = self.accent_index.min(4);
        self.control_scale = clamp(self.control_scale, 0.5, 2.0, 1.0);
        self.sidebar.width_expanded = clamp(self.sidebar.width_expanded, 120.0, 420.0, 226.0);
        self.sidebar.width_collapsed = clamp(self.sidebar.width_collapsed, 40.0, 160.0, 64.0);
        self.library.album_tile_size = clamp(self.library.album_tile_size, 80.0, 340.0, 168.0);
        self.library.song_row_height = clamp(self.library.song_row_height, 28.0, 96.0, 46.0);
        for band in self.equalizer.bands.iter_mut() {
            *band = clamp(*band, -12.0, 12.0, 0.0);
        }
        self.equalizer.preamp = clamp(self.equalizer.preamp, -12.0, 12.0, 0.0);
        self.playback.volume = clamp(self.playback.volume, 0.0, 1.0, 0.7);
        if !self.playback.last_position_secs.is_finite()
            || self.playback.last_position_secs < 0.0
            || self.playback.last_position_secs > 7.0 * 24.0 * 3600.0
        {
            self.playback.last_position_secs = 0.0;
        }
        // Bound hand-edited lists so a pathological config stays small.
        self.playback.library_dirs.truncate(64);
        self.plugins.enabled.truncate(256);
        self.plugins.search_paths.truncate(64);
        self.playlists.truncate(100);
        let mut names = std::collections::HashSet::new();
        self.playlists.retain(|p| {
            let name: String = p.name.trim().chars().take(80).collect();
            if name.is_empty() || !names.insert(name.clone()) { return false; }
            true
        });
        for p in self.playlists.iter_mut() {
            p.name = p.name.trim().chars().take(80).collect();
            let mut seen = std::collections::HashSet::new();
            p.track_paths.retain(|s| !s.trim().is_empty() && seen.insert(s.clone()));
        }
        if !matches!(self.playback.repeat.as_str(), "off" | "all" | "one") {
            self.playback.repeat = "all".into();
        }
    }

    /// Create a playlist; returns its index, or None for an empty/duplicate name.
    pub fn create_playlist(&mut self, name: &str) -> Option<usize> {
        let name: String = name.trim().chars().take(80).collect();
        if name.is_empty() || self.playlists.len() >= 100 { return None; }
        if self.playlists.iter().any(|p| p.name == name) { return None; }
        self.playlists.push(PlaylistConfig { name, track_paths: Vec::new() });
        Some(self.playlists.len() - 1)
    }

    /// Rename a playlist; returns false for an empty/duplicate name or bad index.
    pub fn rename_playlist(&mut self, index: usize, name: &str) -> bool {
        let name: String = name.trim().chars().take(80).collect();
        if name.is_empty() || index >= self.playlists.len() { return false; }
        if self.playlists.iter().enumerate().any(|(i, p)| i != index && p.name == name) {
            return false;
        }
        self.playlists[index].name = name;
        true
    }

    /// Add paths to a playlist; returns the number of newly added tracks.
    pub fn playlist_add(&mut self, index: usize, paths: &[String]) -> usize {
        let Some(p) = self.playlists.get_mut(index) else { return 0 };
        let mut added = 0;
        for path in paths {
            if path.is_empty() || p.track_paths.len() >= 20_000 { break; }
            if !p.track_paths.contains(path) {
                p.track_paths.push(path.clone());
                added += 1;
            }
        }
        added
    }

    /// Remove one track by path; returns true if it was present.
    pub fn playlist_remove(&mut self, index: usize, path: &str) -> bool {
        let Some(p) = self.playlists.get_mut(index) else { return false };
        if let Some(pos) = p.track_paths.iter().position(|s| s == path) {
            p.track_paths.remove(pos);
            true
        } else { false }
    }

    /// Persist to disk atomically (write temp file, then rename) so a crash
    /// mid-save cannot truncate the config. Errors are non-fatal.
    pub fn save(&self) {
        let path = config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            // Per-process temp name: two running instances must not write
            // through the same temp file and rename each other's halves.
            let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
            if fs::write(&tmp, text).is_ok() {
                let _ = fs::rename(&tmp, &path);
            }
        }
    }

    /// Path to the config file (useful for Settings > Open config file).
    pub fn path() -> PathBuf {
        config_path()
    }

    /// Default plugin directory, always scanned in addition to
    /// `plugins.search_paths`.
    pub fn plugins_dir() -> PathBuf {
        config_dir().join("plugins")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_config_missing_fields_keeps_known_values() {
        let cfg: Config = serde_json::from_str(r#"{"accent_index":3}"#).unwrap();
        assert_eq!(cfg.accent_index, 3);
        assert_eq!(cfg.sidebar.width_expanded, 226.0);
        assert_eq!(cfg.playback.volume, 0.7);
    }

    #[test]
    fn sanitize_clamps_extremes_and_nan() {
        let mut cfg = Config::default();
        cfg.control_scale = f32::NAN;
        cfg.library.album_tile_size = 100000.0;
        cfg.equalizer.bands = [99.0; 5];
        cfg.playback.volume = -3.0;
        cfg.sanitize();
        assert_eq!(cfg.control_scale, 1.0);
        assert_eq!(cfg.library.album_tile_size, 340.0);
        assert_eq!(cfg.equalizer.bands, [12.0; 5]);
        assert_eq!(cfg.playback.volume, 0.0);
    }

    #[test]
    fn playlist_crud_and_sanitize() {
        let mut cfg = Config::default();
        let i = cfg.create_playlist("  深夜  ").unwrap();
        assert_eq!(cfg.playlists[i].name, "深夜");
        assert_eq!(cfg.create_playlist("深夜"), None);
        assert_eq!(cfg.create_playlist("   "), None);
        assert_eq!(cfg.playlist_add(i, &["a.mp3".into(), "b.mp3".into(), "a.mp3".into()]), 2);
        assert!(!cfg.playlist_remove(i, "missing.mp3"));
        assert!(cfg.playlist_remove(i, "a.mp3"));
        assert_eq!(cfg.playlists[i].track_paths, vec!["b.mp3"]);
        assert!(cfg.rename_playlist(i, "清晨"));
        assert!(!cfg.rename_playlist(i, "   "));
        assert!(!cfg.rename_playlist(99, "x"));
        cfg.playlists.push(PlaylistConfig { name: "清晨".into(), track_paths: vec!["x".into()] });
        cfg.playlists.push(PlaylistConfig { name: "  ".into(), track_paths: vec![] });
        cfg.sanitize();
        assert_eq!(cfg.playlists.len(), 1);
        assert_eq!(cfg.playlists[0].name, "清晨");
    }
}
