// Release builds are a GUI app: without this, Windows opens a black console
// window next to the player on double-click, and closing it kills the app.
// Debug builds keep the console for development. Crash/startup diagnostics
// already go to %TEMP% log files + a native dialog, so nothing is lost.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod eq;
mod library;
mod media_keys;
mod model;
mod plugin;
mod screenshot;
mod theme;

use audio::AudioEngine;
use config::{Config, EqualizerConfig, ThemeModeSetting};
use eq::{EqSnapshot, EQ_FREQUENCIES, EQ_LABELS};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::{Icon, Sizable, StyledExt, Theme, ThemeMode, TitleBar};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use library::Library;
use model::{rand_u64, sequential_candidates, shuffled_positions, MiniStyle, NavItem, NowPlayingLayout, RepeatMode};
use smol::Timer;
use std::path::PathBuf;
use std::time::Duration;
use theme::{GrooveTheme, ACCENTS};

gpui_kit::actions!(
    groove,
    [
        PlayPause,
        NextTrack,
        PrevTrack,
        ToggleNowPlaying,
        ToggleSidebar,
        ToggleShuffle,
        CycleRepeat,
        ToggleQueue,
        ToggleMini,
        ToggleMiniStyle,
        ToggleNPLayout,
        ToggleEqualizer,
        QuitApp
    ]
);

const FULL_W: f32 = 1320.;
const FULL_H: f32 = 840.;
const MINI_W: f32 = 420.;
const MINI_H: f32 = 148.;

fn main() {
    install_crash_handler();
    log_startup("== app start ==");
    let screenshot_dir = screenshot::parse_args(std::env::args().skip(1));
    if let Some(dir) = &screenshot_dir {
        log_startup(&format!("screenshot mode: output dir {dir:?}"));
        let _ = std::fs::create_dir_all(dir);
    }
    let dirs: Vec<PathBuf> = if screenshot_dir.is_some() {
        Vec::new()
    } else {
        std::env::args_os()
            .skip(1)
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .collect()
    };
    log_startup(&format!("music dirs: {dirs:?}"));

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            log_startup("app.run callback entered");
            gpui_kit::init(cx);
            // Record what the platform font backend can see: an empty list means
            // text layout will fail, and this line is the fastest way to tell.
            let families = cx.text_system().all_font_names();
            log_startup(&format!("system font families: {}", families.len()));
            // Register an embedded fallback font so a system with no enumerable
            // fonts (or an odd font setup) never panics at first layout.
            let font_result = cx.text_system().add_fonts(vec![
                std::borrow::Cow::Borrowed(
                    include_bytes!("../assets/DejaVuSans.ttf") as &'static [u8],
                ),
                std::borrow::Cow::Borrowed(
                    include_bytes!("../assets/DejaVuSans-Bold.ttf") as &'static [u8],
                ),
            ]);
            match &font_result {
                Ok(()) => log_startup("embedded fallback font registered"),
                Err(e) => log_startup(&format!("embedded font registration failed: {e:#}")),
            }
            // Honour the persisted Mode from the first frame (not always Dark).
            let boot_config = Config::load();
            GrooveTheme::set_accent(boot_config.accent_index);
            GrooveTheme::set_dark(boot_config.mode.is_dark());
            Theme::change(
                if boot_config.mode.is_dark() { ThemeMode::Dark } else { ThemeMode::Light },
                None,
                cx,
            );

            cx.bind_keys([
                KeyBinding::new("space", PlayPause, None),
                KeyBinding::new("right", NextTrack, None),
                KeyBinding::new("left", PrevTrack, None),
                KeyBinding::new("escape", ToggleNowPlaying, None),
                KeyBinding::new("ctrl-q", ToggleQueue, None),
                KeyBinding::new("ctrl-m", ToggleMini, None),
                KeyBinding::new("ctrl-shift-m", ToggleMiniStyle, None),
                KeyBinding::new("ctrl-l", ToggleNPLayout, None),
                KeyBinding::new("ctrl-e", ToggleEqualizer, None),
                KeyBinding::new("alt-f4", QuitApp, None),
            ]);
            cx.on_action(|_: &QuitApp, cx: &mut App| cx.quit());

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    None, size(px(FULL_W), px(FULL_H)), cx,
                )),
                window_background: WindowBackgroundAppearance::MicaBackdrop,
                // Smallest mini-player size; prevents a degenerate window
                // while still allowing every mini style.
                window_min_size: Some(size(px(340.), px(148.))),
                ..TitleBar::window_options()
            };

            match gpui_kit::open_window(options, cx, move |window, cx| {
                window.set_window_title("Groove 音乐");
                cx.new(|cx| Groove::new(window, cx, dirs.clone(), screenshot_dir.clone()))
            }) {
                Ok(_) => { log_startup("main window opened OK"); }
                Err(e) => {
                    report_fatal("打开主窗口失败", &format!("{e:#}"));
                }
            }
        });
    log_startup("== app exited normally ==");
}

/// Log file used by the crash handler so double-clicked launches leave a trace.
fn crash_log_path() -> PathBuf {
    std::env::temp_dir().join("groove-rs-crash.log")
}

/// Append a startup milestone to a log file so a crash can be localised to the
/// exact phase (window creation, renderer init, first frame, ...).
pub(crate) fn log_startup(msg: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("groove-rs-startup.log");
    // Keep the log bounded: start fresh once it passes ~1 MB.
    if std::fs::metadata(&path).map(|m| m.len() > 1_000_000).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "[{secs}] {msg}");
    }
}

/// Install a panic hook that writes the panic + backtrace to a log file and,
/// on Windows, shows a native message box — so a double-click crash is visible
/// instead of the console window just flashing and closing.
fn install_crash_handler() {
    // Route `log`/`env_logger`-style diagnostics to a file too when available.
    std::panic::set_hook(Box::new(|info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".into());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<non-string panic>".into()
        };
        let backtrace = std::backtrace::Backtrace::force_capture();
        let msg = format!("panic at {location}\n{payload}\n{backtrace}\n");
        // Append so a second crash does not erase the first one's trace.
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(crash_log_path())
        {
            let _ = writeln!(f, "{msg}");
        }
        eprintln!("{msg}");
        native_error_dialog("Groove 音乐 崩溃", &format!("{msg}\n日志: {}", crash_log_path().display()));
    }));
}

/// Report a fatal startup error (no panic involved): write log + show dialog.
fn report_fatal(title: &str, detail: &str) {
    let msg = format!("{title}\n\n{detail}");
    let _ = std::fs::write(crash_log_path(), &msg);
    eprintln!("{msg}");
    native_error_dialog("Groove 音乐 启动失败", &msg);
}

/// Show a native error dialog. On Windows this uses `MessageBoxW`; elsewhere it
/// is a no-op (the message is still written to stderr / the crash log).
#[cfg(windows)]
fn native_error_dialog(title: &str, text: &str) {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hwnd: *mut core::ffi::c_void, text: *const u16, caption: *const u16, utype: u32) -> i32;
    }
    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }
    let t = wide(text);
    let c = wide(title);
    unsafe {
        MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), 0x10 /* MB_ICONERROR */);
    }
}

#[cfg(not(windows))]
fn native_error_dialog(_title: &str, _text: &str) {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaylistEditor {
    Create,
    Rename(usize),
}

struct Groove {
    library: Library,
    audio: Option<AudioEngine>,
    current: Option<usize>,
    playing: bool,
    position: Duration,
    volume: f32,
    nav: NavItem,
    query: String,
    now_playing: bool,
    shuffle: bool,
    repeat: RepeatMode,
    sidebar_collapsed: bool,
    queue_open: bool,
    mini: bool,
    mini_style: MiniStyle,
    np_layout: NowPlayingLayout,
    control_scale: f32,
    /// Persistent, user-editable configuration (JSON on disk).
    config: Config,
    /// Whether the equalizer popover is visible.
    eq_open: bool,
    /// Shared, live EQ parameters pushed to the audio callback.
    eq: eq::EqController,
    /// One vertical slider per EQ band (LOW .. HIGH).
    eq_band_states: Vec<Entity<SliderState>>,
    /// Pre-amplification slider (dB).
    eq_preamp_state: Entity<SliderState>,
    /// Cached EQ snapshot used to draw the response curve.
    eq_snapshot: EqSnapshot,
    /// Selected album id for the album detail page (None => library grid).
    selected_album: Option<usize>,
    /// Music folders in use (CLI args, else persisted, else defaults).
    dirs: Vec<PathBuf>,
    /// Current play queue (track ids in play order). Set from the list /
    /// album / queue the user started playback from, not the search filter.
    queue_ids: Vec<usize>,
    /// Whether the audio engine actually holds a loaded source.
    loaded: bool,
    /// Transient user-facing notice (play failure, no audio device, ...).
    notice: Option<String>,
    /// Last user seek, so position sync does not fight the progress drag.
    last_seek: Option<std::time::Instant>,
    /// Poll counter used to persist playback position periodically.
    poll_ticks: u32,
    /// True while a background library scan is running.
    scanning: bool,
    /// Scroll handle for lyrics auto-scroll.
    lyrics_scroll: ScrollHandle,
    /// Last (track, lyric line) we auto-scrolled to.
    last_lyric_scrolled: Option<(usize, usize)>,
    /// Config-save throttling (slider drags fire many events per second).
    last_save: Option<std::time::Instant>,
    save_pending: bool,
    /// Plugins discovered on disk at startup (enabled state in config).
    plugins: Vec<plugin::DiscoveredPlugin>,
    /// Plugin discovery problems, shown in Settings > Debug.
    plugin_errors: Vec<String>,
    /// EQ presets offered by enabled eq-preset plugins.
    plugin_eq_presets: Vec<plugin::PluginEqPreset>,
    /// Track index already scrobbled for the current playback.
    scrobbled_for: Option<usize>,
    /// Real seconds spent in `playing` state on the current track, for the
    /// scrobble threshold. Seeking does not add to this.
    listened_secs: f64,
    /// Last poll instant, to accumulate `listened_secs` by elapsed time.
    last_listen_tick: Option<std::time::Instant>,
    plugin_themes: Vec<plugin::PluginTheme>,
    plugin_np_info: Option<(usize, plugin::NowPlayingInfo)>,
    /// (plugin_id, text) so disabling that plugin clears exactly its badge.
    plugin_badge: Option<(String, String)>,
    /// System media keys (Windows SMTC); no-op elsewhere.
    media_keys: media_keys::MediaKeys,
    /// Virtualized-list scroll handles (song table / queue / album / playlists).
    song_list_scroll: UniformListScrollHandle,
    queue_scroll: UniformListScrollHandle,
    album_list_scroll: UniformListScrollHandle,
    album_grid_scroll: UniformListScrollHandle,
    playlist_scroll: UniformListScrollHandle,
    /// Custom playlist state.
    selected_playlist: Option<usize>,
    playlist_editor: Option<PlaylistEditor>,
    playlist_picker_open: bool,
    playlist_name_state: Entity<InputState>,
    playlist_picker_state: Entity<InputState>,
    /// Canonical path -> library track id, rebuilt on every library scan so
    /// playlists (stored by path) survive rescans and reordering.
    path_to_id: std::collections::HashMap<String, usize>,
    /// Screenshot mode output dir (CI); None in normal runs.
    screenshot_dir: Option<PathBuf>,
    search_state: Entity<InputState>,
    progress_state: Entity<SliderState>,
    volume_state: Entity<SliderState>,
    _subscriptions: Vec<Subscription>,
}

impl Groove {
    fn new(window: &mut Window, cx: &mut Context<Self>, mut dirs: Vec<PathBuf>, screenshot_dir: Option<PathBuf>) -> Self {
        // Cross-platform home: Windows has no `HOME`, so fall back to `USERPROFILE`.
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from);
        // Load persisted settings first: remembered music folders and
        // playback state come from here.
        let screenshot_mode = screenshot_dir.is_some();
        let config = if screenshot_mode { Config::default() } else { Config::load() };
        if dirs.is_empty() {
            dirs = config
                .playback
                .library_dirs
                .iter()
                .map(PathBuf::from)
                .filter(|p| p.exists())
                .collect();
        }
        if dirs.is_empty() {
            let demo = PathBuf::from("/workspace/groove-demo-music");
            if demo.exists() { dirs.push(demo); }
            if let Some(home) = &home {
                let music = home.join("Music");
                if music.exists() { dirs.push(music); }
            }
        }
        // Cover cache lives in the OS temp dir on every platform (no `/tmp` on Windows).
        let cache = std::env::temp_dir().join("groove-rs-covers");
        log_startup(&format!("scanning library dirs={dirs:?} cache={cache:?}"));
        // Scan on a background thread: a large library used to block the
        // first frame for as long as metadata/cover extraction took.
        let library = if screenshot_mode { screenshot::demo_library() } else { Library { tracks: vec![], albums: vec![] } };
        if !screenshot_mode {
            let scan_dirs = dirs.clone();
            let restore_path = if config.playback.remember_playback
                && !config.playback.last_track_path.is_empty()
            {
                Some(config.playback.last_track_path.clone())
            } else {
                None
            };
            let restore_pos = Duration::from_secs_f64(config.playback.last_position_secs);
            cx.spawn(async move |this, cx| {
                let result = smol::unblock(move || Library::scan(&scan_dirs, &cache)).await;
                let _ = this.update(cx, |this, cx| {
                    this.apply_scan(result, restore_path, restore_pos, cx);
                });
            })
            .detach();
        }
        GrooveTheme::set_accent(config.accent_index.min(ACCENTS.len() - 1));
        GrooveTheme::set_dark(config.mode.is_dark());

        // Build the live equalizer controller from persisted settings and hand
        // a handle to the audio engine before playback starts.
        let eq_snapshot = EqSnapshot {
            enabled: config.equalizer.enabled,
            bands: config.equalizer.bands,
            preamp: config.equalizer.preamp,
        };
        let eq = eq::EqController::new(eq_snapshot);
        log_startup("initialising audio engine");
        let audio = if screenshot_mode { None } else { AudioEngine::new(eq.clone()).ok() };
        log_startup(if audio.is_some() { "audio engine OK" } else { "audio engine unavailable (no device) - continuing" });

        let search_state =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索音乐、歌手或专辑"));
        let playlist_name_state =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入播放列表名称").submit_on_enter(true));
        let playlist_picker_state =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索要添加的音乐"));
        let progress_state = cx.new(|_| SliderState::new().min(0.0).max(100.0).step(0.1));
        let volume_state = cx.new(|_| {
            SliderState::new().min(0.0).max(1.0).step(0.01)
                .default_value(if config.playback.remember_playback { config.playback.volume } else { 0.7 })
        });

        // Vertical EQ band sliders (-12 .. +12 dB) and preamp slider.
        let eq_band_states: Vec<Entity<SliderState>> = (0..5)
            .map(|i| {
                cx.new(|_| {
                    SliderState::new()
                        .min(-12.0)
                        .max(12.0)
                        .step(0.5)
                        .default_value(config.equalizer.bands[i])
                })
            })
            .collect();
        let eq_preamp_state = cx.new(|_| {
            SliderState::new()
                .min(-12.0)
                .max(12.0)
                .step(0.5)
                .default_value(config.equalizer.preamp)
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(&search_state, window, {
            let search_state = search_state.clone();
            move |this, _, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.query = search_state.read(cx).value().to_string();
                    cx.notify();
                }
            }
        }));
        subscriptions.push(cx.subscribe_in(&playlist_name_state, window, {
            let state = playlist_name_state.clone();
            move |this, _, ev: &InputEvent, _window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    let value = state.read(cx).value().to_string();
                    this.commit_playlist_name(&value);
                    cx.notify();
                }
            }
        }));
        subscriptions.push(cx.subscribe_in(&playlist_picker_state, window, {
            move |this, _, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) { cx.notify(); }
            }
        }));
        subscriptions.push(cx.subscribe_in(&progress_state, window, {
            move |this, _, ev: &SliderEvent, _window, cx| {
                if let SliderEvent::Change(SliderValue::Single(value)) = ev {
                    let Some(id) = this.current else { return };
                    let Some(track) = this.library.tracks.get(id) else { return };
                    let total = track.duration.as_secs_f32();
                    this.position = Duration::from_secs_f32((value / 100.0 * total).max(0.0));
                    this.last_seek = Some(std::time::Instant::now());
                    if this.loaded {
                        if let Some(a) = &this.audio {
                            if !a.seek(this.position) {
                                this.position = a.position();
                                this.notice = Some("此文件不支持拖动进度".into());
                            }
                        }
                    }
                    cx.notify();
                }
            }
        }));
        subscriptions.push(cx.subscribe_in(&volume_state, window, {
            move |this, _, ev: &SliderEvent, _window, cx| {
                if let SliderEvent::Change(SliderValue::Single(value)) = ev {
                    this.volume = *value;
                    if let Some(a) = &this.audio { a.set_volume(*value); }
                    this.save_config();
                    cx.notify();
                }
            }
        }));

        // Each EQ band slider writes into the shared snapshot so the change is
        // audible on the next audio callback, and marks the preset "Custom".
        for i in 0..5 {
            subscriptions.push(cx.subscribe_in(&eq_band_states[i], window, {
                move |this, _, ev: &SliderEvent, _window, cx| {
                    if let SliderEvent::Change(SliderValue::Single(value)) = ev {
                        this.eq_snapshot.bands[i] = *value;
                        this.config.equalizer.bands[i] = *value;
                        this.config.equalizer.preset = "Custom".into();
                        this.push_eq();
                        this.save_config();
                        cx.notify();
                    }
                }
            }));
        }
        subscriptions.push(cx.subscribe_in(&eq_preamp_state, window, {
            move |this, _, ev: &SliderEvent, _window, cx| {
                if let SliderEvent::Change(SliderValue::Single(value)) = ev {
                    this.eq_snapshot.preamp = *value;
                    this.config.equalizer.preamp = *value;
                    this.config.equalizer.preset = "Custom".into();
                    this.push_eq();
                    this.save_config();
                    cx.notify();
                }
            }
        }));

        cx.spawn(async move |this, cx| {
            loop {
                Timer::after(Duration::from_millis(200)).await;
                let alive = this
                    .update(cx, |this, cx| {
                        let mut dirty = false;
                        // System media keys: apply on the UI thread, then
                        // push state back to the OS (deduped inside).
                        for cmd in this.media_keys.poll() {
                            this.apply_media_command(cmd, cx);
                            dirty = true;
                        }
                        this.sync_media_keys();
                        // Flush throttled config saves even while paused.
                        if this.save_pending
                            && this.last_save.map(|t| t.elapsed() >= Duration::from_millis(400)).unwrap_or(true)
                        {
                            this.save_pending = false;
                            this.last_save = Some(std::time::Instant::now());
                            this.config.save();
                        }
                        // Accumulate real listening time for scrobble:
                        // only while actually playing, by elapsed time, so
                        // dragging the progress bar cannot fake a listen.
                        {
                            let now = std::time::Instant::now();
                            if let Some(last) = this.last_listen_tick {
                                this.listened_secs += plugin::listened_delta(
                                    now.duration_since(last),
                                    this.playing && this.loaded && this.current.is_some());
                            }
                            this.last_listen_tick = Some(now);
                        }
                        if this.playing {
                            let finished = this.loaded
                                && this.audio.as_ref().map(|a| a.finished()).unwrap_or(false);
                            if finished {
                                this.advance(true, cx);
                            } else if let Some(a) = &this.audio {
                                this.position = a.position();
                                if let Some(id) = this.current {
                                    if this.scrobbled_for != Some(id) {
                                        if let Some(track) = this.library.tracks.get(id) {
                                            if plugin::scrobble_due(
                                                this.listened_secs,
                                                track.duration.as_secs_f64()) {
                                                this.scrobbled_for = Some(id);
                                                plugin::notify_scrobble(
                                                    &this.plugins,
                                                    &this.config.plugins.enabled,
                                                    &plugin::TrackInfo::from(track),
                                                    this.listened_secs);
                                            }
                                        }
                                    }
                                }
                            }
                            // Remember where we are, roughly every 5 seconds.
                            this.poll_ticks = this.poll_ticks.wrapping_add(1);
                            if this.poll_ticks % 25 == 0 {
                                this.save_config();
                            }
                            dirty = true;
                        }
                        // Lyrics auto-scroll: keep the active line in view.
                        if this.now_playing
                            && this.np_layout == NowPlayingLayout::Lyrics
                            && this.config.now_playing.show_lyrics
                        {
                            if let Some(id) = this.current {
                                if let Some(idx) = this
                                    .library
                                    .tracks
                                    .get(id)
                                    .and_then(|t| t.lyric_index_at(this.position))
                                {
                                    if this.last_lyric_scrolled != Some((id, idx)) {
                                        this.last_lyric_scrolled = Some((id, idx));
                                        this.lyrics_scroll.scroll_to_item(idx.saturating_sub(2));
                                        dirty = true;
                                    }
                                }
                            }
                        }
                        if dirty {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive { break; }
            }
        })
        .detach();

        let notice = if screenshot_mode {
            None
        } else if audio.is_none() {
            Some("未检测到音频输出设备，播放不可用".to_string())
        } else {
            Some("正在扫描音乐库…".to_string())
        };
        let remember = config.playback.remember_playback;
        let plugin_discovery = plugin::discover(&config.plugins.search_paths, &Config::plugins_dir());
        log_startup(&format!(
            "plugins discovered={} errors={}",
            plugin_discovery.plugins.len(),
            plugin_discovery.errors.len()
        ));
        // Fetch plugin EQ presets in the background (enabled plugins only).
        {
            let plugins = plugin_discovery.plugins.clone();
            let enabled = config.plugins.enabled.clone();
            if plugins.iter().any(|p| enabled.contains(&p.manifest.id)
                && (p.manifest.has(plugin::Capability::EqPreset)
                    || p.manifest.has(plugin::Capability::Theme)
                    || p.manifest.has(plugin::Capability::Badge))) {
                cx.spawn(async move |this, cx| {
                    let (presets, themes, badge) = smol::unblock(move || {
                        (plugin::request_eq_presets(&plugins, &enabled),
                         plugin::request_themes(&plugins, &enabled),
                         plugin::request_badge(&plugins, &enabled, None))
                    }).await;
                    let _ = this.update(cx, |this, cx| {
                        // The user may have disabled a plugin while this was
                        // in flight; never resurrect its chips/badge.
                        let enabled = this.config.plugins.enabled.clone();
                        this.plugin_eq_presets = presets.into_iter()
                            .filter(|p| enabled.contains(&p.plugin_id)).collect();
                        this.plugin_themes = themes.into_iter()
                            .filter(|t| enabled.contains(&t.plugin_id)).collect();
                        this.plugin_badge = badge
                            .filter(|(id, _)| enabled.contains(id));
                        let selected = this.config.plugin_theme.clone();
                        if !selected.is_empty() {
                            if let Some(theme) = this.plugin_themes.iter()
                                .find(|t| format!("{}:{}", t.plugin_id, t.name) == selected).cloned() {
                                this.apply_plugin_theme(&theme, None, cx);
                            }
                        }
                        cx.notify();
                    });
                }).detach();
            }
        }
        let hwnd = {
            #[cfg(windows)]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                match window.window_handle() {
                    Ok(handle) => match handle.as_raw() {
                        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
                        _ => None,
                    },
                    Err(_) => None,
                }
            }
            #[cfg(not(windows))]
            {
                let _ = &window;
                None
            }
        };
        let (media_keys, media_keys_error) = media_keys::MediaKeys::new(hwnd);
        if let Some(e) = media_keys_error {
            log_startup(&e);
        } else {
            log_startup("media keys ready");
        }
        // Screenshot sequence (CI): walk the pages, capture each via
        // offscreen render_to_image, then quit. Best-effort per page with
        // an overall watchdog so CI never hangs.
        if let Some(out_dir) = screenshot_dir.clone() {
            cx.spawn_in(window, async move |this, cx| {
                let started = std::time::Instant::now();
                // Let the first frame render before touching state.
                Timer::after(Duration::from_millis(900)).await;
                for (stem, label) in screenshot::PAGES {
                    if started.elapsed() > screenshot::total_timeout() {
                        log_startup("screenshot: watchdog timeout, stopping");
                        break;
                    }
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.apply_screenshot_page(stem, window, cx);
                    });
                    // Let layout/paint settle (cover decode, animations).
                    Timer::after(Duration::from_millis(800)).await;
                    let path = out_dir.join(format!("{stem}.png"));
                    let result = this.update_in(cx, |_this, window, _cx| {
                        window.render_to_image().and_then(|img| {
                            img.save(&path).map_err(anyhow::Error::from)
                        })
                    });
                    match result {
                        Ok(Ok(())) => log_startup(&format!("screenshot ok: {label} -> {path:?}")),
                        Ok(Err(e)) => log_startup(&format!("screenshot FAILED: {label}: {e:#}")),
                        Err(e) => log_startup(&format!("screenshot FAILED: {label}: entity gone: {e:?}")),
                    }
                }
                log_startup("screenshot: sequence done, quitting");
                let _ = this.update_in(cx, |_this, _window, cx| cx.quit());
            }).detach();
        }

        let path_to_id = library
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (t.path.to_string_lossy().to_string(), i))
            .collect();
        Self {
            library, audio,
            media_keys,
            song_list_scroll: UniformListScrollHandle::new(),
            queue_scroll: UniformListScrollHandle::new(),
            album_list_scroll: UniformListScrollHandle::new(),
            album_grid_scroll: UniformListScrollHandle::new(),
            playlist_scroll: UniformListScrollHandle::new(),
            playlist_name_state,
            playlist_picker_state,
            playlist_editor: None,
            playlist_picker_open: false,
            selected_playlist: None,
            path_to_id,
            current: if screenshot_mode { Some(0) } else { None },
            playing: screenshot_mode,
            position: if screenshot_mode { Duration::from_secs(42) } else { Duration::ZERO },
            volume: if remember { config.playback.volume } else { 0.7 },
            nav: NavItem::Home, query: String::new(), now_playing: false,
            shuffle: remember && config.playback.shuffle,
            repeat: if remember { parse_repeat(&config.playback.repeat) } else { RepeatMode::All },
            sidebar_collapsed: config.sidebar.collapsed,
            queue_open: false, mini: false,
            mini_style: parse_mini_style(&config.mini_style),
            np_layout: parse_np_layout(&config.now_playing.layout),
            control_scale: config.control_scale,
            config, eq_open: false, eq, eq_band_states, eq_preamp_state, eq_snapshot,
            selected_album: None,
            dirs, queue_ids: if screenshot_mode { (0..12).collect() } else { Vec::new() }, loaded: false, notice,
            scanning: !screenshot_mode, lyrics_scroll: ScrollHandle::new(),
            last_lyric_scrolled: None, last_save: None, save_pending: false,
            last_seek: None, poll_ticks: 0,
            plugins: plugin_discovery.plugins,
            plugin_errors: plugin_discovery.errors,
            plugin_eq_presets: Vec::new(),
            scrobbled_for: None,
            listened_secs: 0.0,
            last_listen_tick: None,
            plugin_themes: Vec::new(),
            plugin_np_info: None,
            plugin_badge: None,
            screenshot_dir,
            search_state, progress_state, volume_state,
            _subscriptions: subscriptions,
        }
    }


    /// Switch UI state to a named page for screenshot mode.
    fn apply_screenshot_page(&mut self, stem: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.now_playing = false;
        self.queue_open = false;
        self.eq_open = false;
        self.selected_album = None;
        self.mini = false;
        self.nav = NavItem::Home;
        match stem {
            "main" => window.resize(size(px(FULL_W), px(FULL_H))),
            "now-playing" => { self.now_playing = true; self.np_layout = NowPlayingLayout::Centered; }
            "lyrics" => { self.now_playing = true; self.np_layout = NowPlayingLayout::Lyrics; }
            "album" => { self.selected_album = Some(0); }
            "queue" => { self.queue_open = true; }
            "equalizer" => { self.eq_open = true; }
            "settings" => { self.nav = NavItem::Settings; }
            "mini" => {
                self.mini = true;
                let (w, h) = self.mini_style.window_size();
                window.resize(size(px(w), px(h)));
            }
            _ => {}
        }
        cx.notify();
    }

    /// Push the current EQ snapshot to the audio engine (no-op if audio failed
    /// to initialise, e.g. in a headless environment).
    fn push_eq(&self) {
        // The audio engine holds a clone of this controller, so pushing here
        // reaches the live callback even if audio init failed at startup.
        self.eq.set(self.eq_snapshot);
    }

    /// Apply a preset: update config, sliders, snapshot and the live audio path.
    fn apply_eq_preset(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (bands, preamp) = EqualizerConfig::preset(name);
        self.config.equalizer.preset = name.into();
        self.config.equalizer.bands = bands;
        self.config.equalizer.preamp = preamp;
        self.eq_snapshot.bands = bands;
        self.eq_snapshot.preamp = preamp;
        for (i, state) in self.eq_band_states.iter().enumerate() {
            state.update(cx, |s, cx| s.set_value(bands[i], window, cx));
        }
        self.eq_preamp_state.update(cx, |s, cx| s.set_value(preamp, window, cx));
        self.push_eq();
        self.save_config();
        cx.notify();
    }

    /// Apply an EQ preset offered by a plugin.
    fn apply_plugin_eq_preset(&mut self, preset: &plugin::PluginEqPreset, window: &mut Window, cx: &mut Context<Self>) {
        self.config.equalizer.preset = format!("插件:{}:{}", preset.plugin_id, preset.name);
        self.config.equalizer.bands = preset.bands;
        self.config.equalizer.preamp = preset.preamp;
        self.eq_snapshot.bands = preset.bands;
        self.eq_snapshot.preamp = preset.preamp;
        for (i, state) in self.eq_band_states.iter().enumerate() {
            state.update(cx, |s, cx| s.set_value(preset.bands[i], window, cx));
        }
        self.eq_preamp_state.update(cx, |s, cx| s.set_value(preset.preamp, window, cx));
        self.push_eq();
        self.save_config();
        cx.notify();
    }

    /// Fetch EQ presets from enabled eq-preset plugins in the background.
    fn refresh_plugin_eq_presets(&self, cx: &mut Context<Self>) {
        let plugins = self.plugins.clone();
        let enabled = self.config.plugins.enabled.clone();
        // Badge too, so enabling a badge plugin shows it without waiting
        // for the next track change (track = current, or none yet).
        let badge_for = self.current;
        let badge_track = badge_for
            .and_then(|i| self.library.tracks.get(i))
            .map(plugin::TrackInfo::from);
        cx.spawn(async move |this, cx| {
            let (presets, themes, badge) = smol::unblock(move || {
                (plugin::request_eq_presets(&plugins, &enabled),
                 plugin::request_themes(&plugins, &enabled),
                 plugin::request_badge(&plugins, &enabled, badge_track.as_ref()))
            }).await;
            let _ = this.update(cx, |this, cx| {
                // Filter by the *current* enabled list: a plugin disabled
                // while this refresh was in flight must not come back.
                let enabled = this.config.plugins.enabled.clone();
                this.plugin_eq_presets = presets.into_iter()
                    .filter(|p| enabled.contains(&p.plugin_id)).collect();
                this.plugin_themes = themes.into_iter()
                    .filter(|t| enabled.contains(&t.plugin_id)).collect();
                if this.current == badge_for {
                    this.plugin_badge = badge
                        .filter(|(id, _)| enabled.contains(id));
                }
                // Re-apply the persisted plugin theme if still offered.
                let selected = this.config.plugin_theme.clone();
                if !selected.is_empty() {
                    if let Some(theme) = this.plugin_themes.iter()
                        .find(|t| format!("{}:{}", t.plugin_id, t.name) == selected).cloned() {
                        this.apply_plugin_theme(&theme, None, cx);
                    }
                }
                cx.notify();
            });
        }).detach();
    }

    /// Concrete dark flag for the configured mode. `System` needs the
    /// window appearance, which background callbacks do not have; they pass
    /// `None` and the current resolved flag is kept.
    fn resolved_dark(&self, system_dark: Option<bool>) -> Option<bool> {
        match self.config.mode {
            ThemeModeSetting::Light => Some(false),
            ThemeModeSetting::Dark => Some(true),
            ThemeModeSetting::System => system_dark,
        }
    }

    fn sync_dark(&mut self, dark: bool, cx: &mut Context<Self>) {
        GrooveTheme::set_dark(dark);
        Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    }

    fn apply_plugin_theme(
        &mut self,
        theme: &plugin::PluginTheme,
        system_dark: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        // The theme's own dark wins; without one, fall back to the mode so
        // a previous plugin theme's dark does not stick around.
        if let Some(dark) = theme.dark.or_else(|| self.resolved_dark(system_dark)) {
            self.sync_dark(dark, cx);
        }
        GrooveTheme::set_override(Some(theme::ThemeOverride {
            accent: theme.accent, accent_hover: theme.accent_hover,
            bg: theme.bg, surface: theme.surface,
            text: theme.text, text_secondary: theme.text_secondary,
        }));
        self.config.plugin_theme = format!("{}:{}", theme.plugin_id, theme.name);
    }

    fn clear_plugin_theme(&mut self, system_dark: Option<bool>, cx: &mut Context<Self>) {
        GrooveTheme::set_override(None);
        self.config.plugin_theme.clear();
        // Restore the mode's dark flag (a light plugin theme must not leave
        // the built-in palette in light mode, or vice versa) and keep the
        // gpui component theme in step.
        if let Some(dark) = self.resolved_dark(system_dark) {
            self.sync_dark(dark, cx);
        }
    }

    /// Toggle the equalizer on/off and push the change live.
    fn toggle_eq(&mut self, cx: &mut Context<Self>) {
        self.eq_snapshot.enabled = !self.eq_snapshot.enabled;
        self.config.equalizer.enabled = self.eq_snapshot.enabled;
        self.push_eq();
        self.save_config();
        cx.notify();
    }

    /// Restore the equalizer to a flat response.
    fn reset_eq(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_eq_preset("Flat", window, cx);
    }

    /// Sync all runtime state into the config struct and persist it.
    fn save_config(&mut self) {
        self.config.accent_index = GrooveTheme::accent_index();
        // NOTE: config.mode is owned by the Settings chips. Deriving it from
        // the resolved dark flag here used to silently turn "跟随系统" into
        // "深色" on the very first save.
        self.config.control_scale = self.control_scale;
        self.config.sidebar.collapsed = self.sidebar_collapsed;
        self.config.now_playing.layout = if self.np_layout == NowPlayingLayout::Centered { "centered".into() } else { "lyrics".into() };
        self.config.playback.volume = self.volume;
        self.config.playback.shuffle = self.shuffle;
        self.config.playback.repeat = match self.repeat {
            RepeatMode::Off => "off", RepeatMode::All => "all", RepeatMode::One => "one",
        }.into();
        if self.config.playback.remember_playback {
            if let Some(id) = self.current {
                if let Some(t) = self.library.tracks.get(id) {
                    self.config.playback.last_track_path = t.path.to_string_lossy().to_string();
                    self.config.playback.last_position_secs = self.position.as_secs_f64();
                }
            }
        } else {
            self.config.playback.last_track_path.clear();
            self.config.playback.last_position_secs = 0.0;
        }
        self.config.playback.library_dirs =
            self.dirs.iter().map(|d| d.to_string_lossy().to_string()).collect();
        self.config.mini_style = match self.mini_style {
            MiniStyle::CoverCard => "cover", MiniStyle::Minimal => "minimal",
            MiniStyle::SquareCover => "square", MiniStyle::Floating => "floating",
        }.into();
        // Throttle disk writes: volume/EQ slider drags call this many times
        // per second. The poll loop flushes the pending save within 400 ms.
        let now = std::time::Instant::now();
        if self.last_save.map(|t| now.duration_since(t) >= Duration::from_millis(400)).unwrap_or(true) {
            self.last_save = Some(now);
            self.save_pending = false;
            self.config.save();
        } else {
            self.save_pending = true;
        }
    }

    /// Apply a finished background scan (initial load or rescan).
    fn apply_scan(
        &mut self,
        result: anyhow::Result<Library>,
        restore_path: Option<String>,
        restore_pos: Duration,
        cx: &mut Context<Self>,
    ) {
        self.scanning = false;
        match result {
            Ok(library) => {
                log_startup(&format!(
                    "library ready: {} tracks, {} albums",
                    library.tracks.len(),
                    library.albums.len()
                ));
                self.path_to_id = library
                    .tracks
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (t.path.to_string_lossy().to_string(), i))
                    .collect();
                self.library = library;
                self.queue_ids = (0..self.library.tracks.len()).collect();
                self.selected_album = None;
                if self.selected_playlist.is_some_and(|i| i >= self.config.playlists.len()) {
                    self.selected_playlist = None;
                }
                if let Some(path) = restore_path {
                    self.current = self
                        .library
                        .tracks
                        .iter()
                        .position(|t| t.path.to_string_lossy() == path);
                    if let Some(id) = self.current {
                        if !self.loaded {
                            let dur = self.library.tracks[id].duration;
                            self.position = restore_pos.min(dur);
                        }
                    }
                }
                self.notice = if self.audio.is_none() {
                    Some("未检测到音频输出设备，播放不可用".into())
                } else if self.library.tracks.is_empty() {
                    Some("音乐库为空：把音乐文件夹拖到窗口上，或放入 ~/Music 后重新扫描".into())
                } else {
                    Some(format!(
                        "已扫描：{} 首歌曲 · {} 张专辑",
                        self.library.tracks.len(),
                        self.library.albums.len()
                    ))
                };
            }
            Err(e) => {
                log_startup(&format!("library scan failed: {e:#}"));
                self.notice = Some(format!("扫描失败：{e:#}"));
            }
        }
        cx.notify();
    }

    /// Add dropped folders/files to the library and rescan.
    fn add_dirs(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let mut added = false;
        for path in paths {
            if path.exists() && !self.dirs.contains(path) {
                self.dirs.push(path.clone());
                added = true;
            }
        }
        if added {
            self.save_config();
            self.rescan(cx);
        }
    }

    fn visible_tracks(&self) -> Vec<usize> { self.library.search(&self.query) }

    /// Resolve a persisted playlist's file paths to current library ids.
    /// Missing files are simply skipped (rescan/adopt queue handles that).
    fn playlist_ids(&self, idx: usize) -> Vec<usize> {
        self.config
            .playlists
            .get(idx)
            .map(|p| p.track_paths.iter().filter_map(|s| self.path_to_id.get(s).copied()).collect())
            .unwrap_or_default()
    }

    /// Commit the create/rename input shown in the playlists view.
    fn commit_playlist_name(&mut self, value: &str) {
        let Some(editor) = self.playlist_editor else { return };
        let ok = match editor {
            PlaylistEditor::Create => self.config.create_playlist(value)
                .map(|idx| { self.selected_playlist = Some(idx); true })
                .unwrap_or(false),
            PlaylistEditor::Rename(i) => self.config.rename_playlist(i, value),
        };
        if ok {
            self.playlist_editor = None;
            self.save_config();
        } else {
            self.notice = Some("播放列表名称不能为空或与已有列表重复".into());
        }
    }

    /// Play a track, keeping the current queue context. Returns success.
    fn play_at(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let Some(track) = self.library.tracks.get(index) else { return false };
        let path = track.path.clone();
        let title = track.display_title().to_string();
        self.current = Some(index);
        self.position = Duration::ZERO;
        self.loaded = false;
        self.last_lyric_scrolled = None;
        let mut result = match &self.audio {
            Some(a) => a.play(&path),
            None => Err(anyhow::anyhow!("no audio device")),
        };
        if result.is_err() {
            // The output device may have appeared/changed since startup
            // (headphones plugged in, default device switched). Recreate
            // the engine once and retry before declaring failure.
            if let Ok(engine) = AudioEngine::new(self.eq.clone()) {
                self.audio = Some(engine);
                if let Some(a) = &self.audio {
                    result = a.play(&path);
                }
            }
        }
        match result {
            Ok(()) => {
                if let Some(a) = &self.audio {
                    a.set_volume(self.volume);
                }
                self.loaded = true;
                self.playing = true;
                self.notice = None;
                self.scrobbled_for = None;
                self.listened_secs = 0.0;
                self.last_listen_tick = None;
                self.plugin_event("track_changed");
                self.plugin_lyrics(index, cx);
                self.plugin_metadata(index, cx);
                self.plugin_np_info = None;
                self.plugin_ui_info(index, cx);
            }
            Err(e) => {
                // A decode failure must not look like "playing" and must
                // not make the poll loop skip through the whole library.
                log_startup(&format!("play failed {}: {e:#}", path.display()));
                if let Some(a) = &self.audio {
                    a.stop();
                }
                self.playing = false;
                self.notice = Some(if self.audio.is_none() {
                    "未检测到音频输出设备，播放不可用".into()
                } else {
                    format!("无法播放《{title}》：格式不支持或文件损坏")
                });
            }
        }
        self.save_config();
        cx.notify();
        self.loaded
    }

    /// Play a track and adopt `ids` as the queue (album / list / queue view).
    fn play_at_in(&mut self, index: usize, ids: Vec<usize>, cx: &mut Context<Self>) {
        if ids.contains(&index) {
            self.queue_ids = ids;
        }
        self.play_at(index, cx);
    }

    /// Notify enabled event plugins; never blocks playback.
    fn plugin_event(&self, event: &str) {
        if let Some(track) = self.current.and_then(|i| self.library.tracks.get(i)) {
            plugin::notify_event(
                &self.plugins,
                &self.config.plugins.enabled,
                event,
                &plugin::TrackInfo::from(track),
            );
        }
    }

    /// If the track has no real lyrics, ask enabled lyrics plugins in the
    /// background and swap the result in when it arrives.
    fn plugin_lyrics(&self, index: usize, cx: &mut Context<Self>) {
        let Some(track) = self.library.tracks.get(index) else { return };
        if !track.lyrics_source.contains("无歌词") {
            return;
        }
        if !self.plugins.iter().any(|p| {
            self.config.plugins.enabled.contains(&p.manifest.id)
                && p.manifest.has(plugin::Capability::Lyrics)
        }) {
            return;
        }
        let plugins = self.plugins.clone();
        let enabled = self.config.plugins.enabled.clone();
        let info = plugin::TrackInfo::from(track);
        let duration = track.duration;
        cx.spawn(async move |this, cx| {
            let result = smol::unblock(move || plugin::request_lyrics(&plugins, &enabled, &info)).await;
            if let Some((plugin_id, text)) = result {
                let _ = this.update(cx, |this, cx| {
                    if !this.config.plugins.enabled.contains(&plugin_id) {
                        return; // disabled while the request was in flight
                    }
                    if let Some(track) = this.library.tracks.get_mut(index) {
                        if track.lyrics_source.contains("无歌词") {
                            track.lyrics = library::parse_lrc(&text)
                                .unwrap_or_else(|| library::plain_lyrics(&text, duration));
                            track.lyrics_source = format!("插件 {plugin_id}");
                            this.last_lyric_scrolled = None;
                            cx.notify();
                        }
                    }
                });
            }
        })
        .detach();
    }

    /// If display metadata is incomplete, ask enabled metadata plugins;
    /// only empty fields are filled, display-only, never written to file.
    fn plugin_metadata(&self, index: usize, cx: &mut Context<Self>) {
        let Some(track) = self.library.tracks.get(index) else { return };
        let incomplete = track.artist.trim().is_empty() || track.album.trim().is_empty()
            || track.year.is_none() || track.genre.trim().is_empty();
        if !incomplete { return; }
        if !self.plugins.iter().any(|p| self.config.plugins.enabled.contains(&p.manifest.id)
            && p.manifest.has(plugin::Capability::Metadata)) {
            return;
        }
        let plugins = self.plugins.clone();
        let enabled = self.config.plugins.enabled.clone();
        let info = plugin::TrackInfo::from(track);
        cx.spawn(async move |this, cx| {
            let result = smol::unblock(move || plugin::request_metadata(&plugins, &enabled, &info)).await;
            if let Some((plugin_id, patch)) = result {
                let _ = this.update(cx, |this, cx| {
                    if !this.config.plugins.enabled.contains(&plugin_id) {
                        return; // disabled while the request was in flight
                    }
                    if let Some(track) = this.library.tracks.get_mut(index) {
                        let mut filled = false;
                        if track.artist.trim().is_empty() {
                            if let Some(v) = &patch.artist { track.artist = v.clone(); filled = true; }
                        }
                        if track.album.trim().is_empty() {
                            if let Some(v) = &patch.album { track.album = v.clone(); filled = true; }
                        }
                        if track.title.trim().is_empty() {
                            if let Some(v) = &patch.title { track.title = v.clone(); filled = true; }
                        }
                        if track.year.is_none() && patch.year.is_some() {
                            track.year = patch.year; filled = true;
                        }
                        if track.genre.trim().is_empty() {
                            if let Some(v) = &patch.genre { track.genre = v.clone(); filled = true; }
                        }
                        if filled {
                            track.metadata_source = format!("插件 {plugin_id}（补全）");
                            track.search_text = format!("{} {} {} {}",
                                track.title, track.artist, track.album_artist, track.album).to_lowercase();
                            cx.notify();
                        }
                    }
                });
            }
        }).detach();
    }

    /// Fetch now-playing extra info and badge text from UI plugins.
    fn plugin_ui_info(&self, index: usize, cx: &mut Context<Self>) {
        let Some(track) = self.library.tracks.get(index) else { return };
        let want_info = self.config.now_playing.show_plugin_info && self.plugins.iter()
            .any(|p| self.config.plugins.enabled.contains(&p.manifest.id)
                && p.manifest.has(plugin::Capability::NowPlayingInfo));
        let want_badge = self.plugins.iter()
            .any(|p| self.config.plugins.enabled.contains(&p.manifest.id)
                && p.manifest.has(plugin::Capability::Badge));
        if !want_info && !want_badge { return; }
        let plugins = self.plugins.clone();
        let enabled = self.config.plugins.enabled.clone();
        let info = plugin::TrackInfo::from(track);
        cx.spawn(async move |this, cx| {
            let (np, badge) = smol::unblock(move || {
                (if want_info { plugin::request_now_playing_info(&plugins, &enabled, &info) } else { None },
                 if want_badge { plugin::request_badge(&plugins, &enabled, Some(&info)) } else { None })
            }).await;
            let _ = this.update(cx, |this, cx| {
                if this.current == Some(index) {
                    let enabled = this.config.plugins.enabled.clone();
                    // Unconditional assignment: a track with no badge/info
                    // clears the previous track's, instead of leaving it
                    // stuck on screen. Results from plugins disabled while
                    // in flight are dropped the same way.
                    if want_info {
                        this.plugin_np_info = np
                            .filter(|info| enabled.contains(&info.plugin_id))
                            .map(|info| (index, info));
                    }
                    if want_badge {
                        this.plugin_badge = badge
                            .filter(|(id, _)| enabled.contains(id));
                    }
                    cx.notify();
                }
            });
        }).detach();
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.current else {
            if let Some(first) = self.visible_tracks().first().copied() {
                let ids = self.visible_tracks();
                self.play_at_in(first, ids, cx);
            }
            return;
        };
        if self.playing {
            if let Some(a) = &self.audio { a.pause(); }
            self.playing = false;
            self.plugin_event("paused");
            self.save_config();
        } else if self.loaded {
            if let Some(a) = &self.audio { a.resume(); }
            self.playing = true;
            self.plugin_event("resumed");
        } else {
            // Restored-from-config state: nothing loaded yet, start the
            // track and seek back to the remembered position.
            let resume_at = self.position;
            if self.play_at(id, cx) && resume_at > Duration::from_secs(1) {
                if let Some(a) = &self.audio { a.seek(resume_at); }
                self.position = resume_at;
            }
            return;
        }
        cx.notify();
    }

    /// Apply a system media-key command. Play/Pause are state-checked so
    /// an OS flyout press never double-toggles against the in-app state.
    fn apply_media_command(&mut self, cmd: media_keys::MediaCommand, cx: &mut Context<Self>) {
        use media_keys::MediaCommand::*;
        match cmd {
            Play => { if !self.playing { self.toggle_play(cx); } }
            Pause => { if self.playing { self.toggle_play(cx); } }
            Toggle => self.toggle_play(cx),
            Next => self.advance(false, cx),
            Previous => self.back(cx),
            Stop => {
                if self.playing {
                    if let Some(a) = &self.audio { a.pause(); }
                    self.playing = false;
                    self.plugin_event("paused");
                }
                self.position = Duration::ZERO;
                if self.loaded {
                    if let Some(a) = &self.audio { a.seek(Duration::ZERO); }
                }
                self.save_config();
                cx.notify();
            }
        }
        self.sync_media_keys();
    }

    /// Push current track/state to the OS media controls (SMTC).
    fn sync_media_keys(&mut self) {
        let track = self.current.and_then(|i| self.library.tracks.get(i));
        self.media_keys.update(media_keys::MediaState {
            has_track: track.is_some(),
            playing: self.playing,
            title: track.map(|t| t.display_title().to_string()).unwrap_or_default(),
            artist: track.map(|t| t.display_artist().to_string()).unwrap_or_default(),
            album: track.map(|t| t.display_album().to_string()).unwrap_or_default(),
            cover: track.and_then(|t| t.cover.clone()),
        });
    }

    /// Queue to navigate within: the adopted queue when it contains the
    /// current track, otherwise every track in the library.
    fn nav_ids(&self) -> Vec<usize> {
        match self.current {
            Some(id) if self.queue_ids.contains(&id) => self.queue_ids.clone(),
            _ => (0..self.library.tracks.len()).collect(),
        }
    }

    fn advance(&mut self, auto: bool, cx: &mut Context<Self>) {
        // Single-track repeat only applies to automatic advance.
        if auto && self.repeat == RepeatMode::One {
            if let Some(id) = self.current {
                self.play_at(id, cx);
                return;
            }
        }
        let ids = self.nav_ids();
        if ids.is_empty() {
            self.playing = false;
            self.loaded = false;
            cx.notify();
            return;
        }
        let len = ids.len();
        let pos = self.current.and_then(|id| ids.iter().position(|i| *i == id));
        // Candidate queue positions in try order. On auto-advance,
        // undecodable files are skipped (bounded, each tried at most once).
        let candidates: Vec<usize> = match pos {
            None => {
                // Nothing playing yet: next starts from the first track
                // (previously this skipped straight to the second).
                if self.shuffle { shuffled_positions(len, None) } else { (0..len).collect() }
            }
            Some(pos) if self.shuffle && len > 1 => shuffled_positions(len, Some(pos)),
            Some(pos) => {
                if auto && self.repeat == RepeatMode::Off {
                    // Stop at the end of the queue — including when the
                    // remaining tracks all fail to decode (previously the
                    // skip loop wrapped around and replayed from the top).
                    if pos + 1 >= len {
                        self.playing = false;
                        self.loaded = false;
                        self.position = Duration::ZERO;
                        self.save_config();
                        cx.notify();
                        return;
                    }
                    ((pos + 1)..len).collect()
                } else {
                    sequential_candidates(pos, len)
                }
            }
        };
        for next in candidates {
            if self.play_at(ids[next], cx) || !auto {
                return;
            }
        }
        self.playing = false;
        self.loaded = false;
        cx.notify();
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        if self.position.as_secs() > 3 && self.loaded {
            self.position = Duration::ZERO;
            if let Some(a) = &self.audio { a.seek(self.position); }
            cx.notify();
            return;
        }
        let ids = self.nav_ids();
        if ids.is_empty() { return; }
        let pos = self.current.and_then(|id| ids.iter().position(|i| *i == id)).unwrap_or(0);
        let prev = if pos == 0 { ids.len() - 1 } else { pos - 1 };
        self.play_at(ids[prev], cx);
    }

    /// Toggle the queue drawer; opening scrolls the current track into
    /// view (the list is virtualized, so this is a deferred scroll).
    fn toggle_queue(&mut self, cx: &mut Context<Self>) {
        self.queue_open = !self.queue_open;
        if self.queue_open {
            self.eq_open = false;
            if let Some(pos) = self.current.and_then(|id| self.nav_ids().iter().position(|i| *i == id)) {
                self.queue_scroll.scroll_to_item(pos, ScrollStrategy::Center);
            }
        }
        cx.notify();
    }

    fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        self.repeat = match self.repeat {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        };
        self.save_config();
        cx.notify();
    }

    fn toggle_shuffle(&mut self, cx: &mut Context<Self>) {
        self.shuffle = !self.shuffle;
        self.save_config();
        cx.notify();
    }

    /// Rescan the music folders without restarting. Playback of the current
    /// file continues; selection is re-matched by path afterwards.
    fn rescan(&mut self, cx: &mut Context<Self>) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        self.notice = Some("正在扫描音乐库…".into());
        cx.notify();
        let cache = std::env::temp_dir().join("groove-rs-covers");
        let dirs = self.dirs.clone();
        let current_path = self
            .current
            .and_then(|i| self.library.tracks.get(i))
            .map(|t| t.path.to_string_lossy().to_string());
        let pos = self.position;
        cx.spawn(async move |this, cx| {
            let result = smol::unblock(move || Library::scan(&dirs, &cache)).await;
            let _ = this.update(cx, |this, cx| {
                this.apply_scan(result, current_path, pos, cx);
            });
        })
        .detach();
    }

    fn toggle_mini(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mini = !self.mini;
        let (w, h) = if self.mini {
            self.mini_style.window_size()
        } else {
            (FULL_W, FULL_H)
        };
        window.resize(size(px(w), px(h)));
        cx.notify();
    }

    fn set_mini_style(&mut self, style: MiniStyle, window: &mut Window, cx: &mut Context<Self>) {
        self.mini_style = style;
        // Keep the window sized for the newly selected style.
        if self.mini {
            let (w, h) = style.window_size();
            window.resize(size(px(w), px(h)));
        }
        cx.notify();
    }

    fn toggle_mini_style(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let styles = MiniStyle::all();
        let idx = styles.iter().position(|s| *s == self.mini_style).unwrap_or(0);
        self.set_mini_style(styles[(idx + 1) % styles.len()], window, cx);
        self.save_config();
    }
}

fn parse_repeat(s: &str) -> RepeatMode {
    match s {
        "off" => RepeatMode::Off,
        "one" => RepeatMode::One,
        _ => RepeatMode::All,
    }
}

fn parse_mini_style(s: &str) -> MiniStyle {
    match s {
        "minimal" => MiniStyle::Minimal,
        "square" => MiniStyle::SquareCover,
        "floating" => MiniStyle::Floating,
        _ => MiniStyle::CoverCard,
    }
}

fn parse_np_layout(s: &str) -> NowPlayingLayout {
    match s {
        "lyrics" => NowPlayingLayout::Lyrics,
        _ => NowPlayingLayout::Centered,
    }
}

impl Render for Groove {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // "跟随系统" really follows the OS appearance, checked per frame
        // (cheap) so toggling the OS theme restyles without a restart.
        // An active plugin theme owns the dark flag until it is cleared,
        // otherwise this would override it back on the very next frame.
        if self.config.mode == ThemeModeSetting::System && !GrooveTheme::has_override() {
            let dark = window.appearance() == WindowAppearance::Dark;
            if GrooveTheme::is_dark() != dark {
                GrooveTheme::set_dark(dark);
                Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
            }
        }
        let total_secs = self
            .current
            .and_then(|i| self.library.tracks.get(i))
            .map(|t| t.duration.as_secs_f32())
            .unwrap_or(1.0)
            .max(0.001);
        let pct = (self.position.as_secs_f32() / total_secs * 100.0).clamp(0.0, 100.0);
        // While the user is dragging (just seeked), don't yank the thumb
        // back to the audio position on every render.
        let recently_seeked = self
            .last_seek
            .map(|t| t.elapsed() < Duration::from_millis(800))
            .unwrap_or(false);
        if !recently_seeked {
            self.progress_state.update(cx, |state, cx| state.set_value(pct, window, cx));
        }
        self.volume_state.update(cx, |state, cx| state.set_value(self.volume, window, cx));

        if self.mini {
            return self.render_mini(cx).into_any_element();
        }

        div()
            .size_full()
            .v_flex()
            .bg(GrooveTheme::bg())
            .text_color(GrooveTheme::text())
            .font_family(".SystemUIFont")
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.add_dirs(paths.paths(), cx);
            }))
            .on_action(cx.listener(|this, _: &PlayPause, window, cx| {
                // Space typed into the search box is text, not play/pause.
                if !this.search_state.read(cx).focus_handle(cx).is_focused(window) {
                    this.toggle_play(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTrack, window, cx| {
                if !this.search_state.read(cx).focus_handle(cx).is_focused(window) {
                    this.advance(false, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PrevTrack, window, cx| {
                if !this.search_state.read(cx).focus_handle(cx).is_focused(window) {
                    this.back(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleNowPlaying, _, cx| {
                // Esc unwinds one layer at a time instead of toggling the
                // Now Playing page from under an open panel.
                if this.eq_open {
                    this.eq_open = false;
                } else if this.queue_open {
                    this.queue_open = false;
                } else if this.now_playing {
                    this.now_playing = false;
                } else if this.selected_album.is_some() {
                    this.selected_album = None;
                } else {
                    this.now_playing = true;
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| { this.sidebar_collapsed = !this.sidebar_collapsed; cx.notify(); }))
            .on_action(cx.listener(|this, _: &ToggleShuffle, _, cx| { this.toggle_shuffle(cx); }))
            .on_action(cx.listener(|this, _: &CycleRepeat, _, cx| this.cycle_repeat(cx)))
            .on_action(cx.listener(|this, _: &ToggleQueue, _, cx| this.toggle_queue(cx)))
            .on_action(cx.listener(|this, _: &ToggleMini, window, cx| this.toggle_mini(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleMiniStyle, window, cx| this.toggle_mini_style(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleNPLayout, _, cx| {
                this.np_layout = match this.np_layout {
                    model::NowPlayingLayout::Centered => model::NowPlayingLayout::Lyrics,
                    model::NowPlayingLayout::Lyrics => model::NowPlayingLayout::Centered,
                };
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleEqualizer, _, cx| {
                this.eq_open = !this.eq_open;
                if this.eq_open { this.queue_open = false; }
                cx.notify();
            }))
            .child(self.title_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .relative()
                    .h_flex()
                    .child(self.sidebar(cx))
                    .child(self.content(window, cx))
                    .when(self.queue_open, |this| this.child(self.queue_panel(cx)))
                    .when(self.eq_open, |this| this.child(self.equalizer_panel(cx))),
            )
            // Now Playing page already has its own transport controls — hide the
            // bottom bar while it is shown so controls are never duplicated.
            .when(!self.now_playing, |this| this.child(self.player_bar(cx)))
            .into_any_element()
    }
}

/// Icon button built on the styled Button component (handles its own id/hover/focus).
fn ibtn(id: &str, icon: IconName, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> impl IntoElement {
    Button::new(id.to_string()).icon(icon).ghost().small().on_click(on_click)
}

/// Icon button with an explicit icon color (for toggles like shuffle/repeat).
fn ibtn_c(
    id: &str,
    icon: IconName,
    color: Hsla,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id.to_string())
        .w(px(30.))
        .h(px(30.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .cursor_pointer()
        .hover(|s| s.bg(GrooveTheme::surface_hover()))
        .on_click(on_click)
        .child(ico(icon, 16., color))
}

fn ico(name: IconName, size: f32, color: Hsla) -> AnyElement {
    Icon::new(name).size(px(size)).text_color(color).into_any_element()
}

impl Groove {
    fn title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(48.))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .bg(GrooveTheme::bg_deep())
            .child(ibtn("nav-back", IconName::ChevronLeft, cx.listener(|this, _, _, cx| {
                if this.now_playing {
                    this.now_playing = false;
                } else if this.selected_album.is_some() {
                    this.selected_album = None;
                } else {
                    this.nav = NavItem::Home;
                }
                cx.notify();
            })))
            .child(
                Input::new(&self.search_state)
                    .w(px(420.))
                    .h(px(32.))
                    .border_0()
                    .bg(GrooveTheme::surface()),
            )
            .child(div().flex_1())
            .child(div().text_sm().text_color(GrooveTheme::text_dim()).child(
                self.notice.clone().unwrap_or_else(|| format!("{} 首歌曲", self.library.tracks.len())),
            ))
            .child(ibtn("settings", IconName::Settings, cx.listener(|this, _, _, cx| {
                this.nav = NavItem::Settings;
                this.now_playing = false;
                cx.notify();
            })))
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let cfg = &self.config.sidebar;
        let collapsed = self.sidebar_collapsed;
        let width = if collapsed { px(cfg.width_collapsed) } else { px(cfg.width_expanded) };
        // Build the visible nav list from config order.
        let mut items: Vec<(NavItem, IconName)> = Vec::new();
        if cfg.show_home { items.push((NavItem::Home, IconName::House)); }
        if cfg.show_my_music { items.push((NavItem::MyMusic, IconName::Music2)); }
        if cfg.show_radio { items.push((NavItem::Radio, IconName::Radio)); }
        if cfg.show_browse { items.push((NavItem::Browse, IconName::Compass)); }
        if cfg.show_playlists { items.push((NavItem::Playlists, IconName::ListMusic)); }
        if cfg.show_settings { items.push((NavItem::Settings, IconName::Settings)); }

        let root = div()
            .w(width)
            .flex_shrink_0()
            .h_full()
            .relative()
            .flex()
            .flex_col()
            .bg(if cfg.acrylic { GrooveTheme::panel() } else { GrooveTheme::bg_deep() });

        // Acrylic gradient wash echoing the original Groove sidebar.
        let with_wash = if cfg.acrylic && !collapsed {
            root.child(
                div().absolute().inset_0()
                    .bg(linear_gradient(
                        90.,
                        linear_color_stop(hsla(0.55, 0.62, 0.72, 0.16), 0.),
                        linear_color_stop(hsla(0.08, 0.55, 0.45, 0.16), 1.),
                    )),
            )
        } else { root };

        with_wash
            .child(
                div()
                    .h(px(76.))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .relative()
                    .child(ibtn("toggle-sidebar", IconName::Menu, cx.listener(|this, _, _, cx| {
                        this.sidebar_collapsed = !this.sidebar_collapsed;
                        this.save_config();
                        cx.notify();
                    })))
                    .when(!collapsed, |this| {
                        this.child(div().text_base().font_semibold().child("Groove 音乐"))
                    }),
            )
            .children(items.into_iter().map(|(nav, icon)| {
                let active = self.nav == nav && !self.now_playing;
                div()
                    .id(format!("nav-{:?}", nav))
                    .h(px(44.))
                    .mx_2()
                    .mb_1()
                    .px_3()
                    .relative()
                    .flex()
                    .items_center()
                    .gap_4()
                    .rounded(px(4.))
                    .bg(if active { GrooveTheme::accent().alpha(0.16) } else { GrooveTheme::panel().alpha(0.0) })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.nav = nav;
                        this.selected_album = None;
                        this.now_playing = false;
                        cx.notify();
                    }))
                    // Accent indicator bar on the active item.
                    .when(active, |this| this.child(
                        div().absolute().left_0().top_2().bottom_2().w(px(3.))
                            .rounded_full().bg(GrooveTheme::accent())
                    ))
                    .child(ico(icon, 18., if active { GrooveTheme::accent() } else { GrooveTheme::text_secondary() }))
                    .when(!collapsed, |this| this.child(div().text_sm().child(nav.label())))
            }))
            .child(div().flex_1())
            // Bottom user panel (original Groove shows account + service).
            .when(cfg.show_user_panel && !collapsed, |this| {
                this.child(
                    div().p_4().mx_3().mb_4().rounded(px(6.))
                        .bg(GrooveTheme::surface().alpha(0.7))
                        .v_flex().gap_1()
                        .child(div().text_sm().child("本地音乐库"))
                        .child(div().text_xs().text_color(GrooveTheme::text_dim())
                            .child(format!("{} 张专辑 · {} 首歌曲",
                                self.library.albums.len(), self.library.tracks.len()))),
                )
            })
    }

    fn content(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.now_playing { return self.now_playing_view(cx).into_any_element(); }
        if self.nav == NavItem::Settings { return self.settings_view(cx).into_any_element(); }
        if let Some(id) = self.selected_album { return self.album_view(id, window, cx).into_any_element(); }
        match self.nav {
            NavItem::Radio => return self.placeholder_view(
                "电台", "Groove 的在线电台不在本地复刻范围内。这里保留导航位置，本地音乐请到「我的音乐」。", cx,
            ).into_any_element(),
            NavItem::Browse => return self.placeholder_view(
                "浏览", "在线商店浏览不在本地复刻范围内。你的本地专辑与歌曲都在「我的音乐」。", cx,
            ).into_any_element(),
            NavItem::Playlists => return self.playlists_view(cx),
            _ => {}
        }
        self.library_view(window, cx).into_any_element()
    }

    /// User-defined playlists view: create/rename/delete playlists on the left,
    /// virtualized track list on the right, plus a searchable song picker for
    /// adding library tracks. Stored by path in config.json.
    fn playlists_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut root = div().flex_1().min_w_0().h_full().flex().px_8().pb_4().gap_6();

        // --- Left column: playlist list + editor ---
        let mut left = div().w(px(240.)).flex_shrink_0().v_flex().gap_2().pt_6();
        left = left.child(
            div().flex().items_center().justify_between()
                .child(div().text_lg().font_semibold().child("播放列表"))
                .child(compact_chip("playlist-new", "+ 新建", false, cx.listener(|this, _, window, cx| {
                    let _ = this.playlist_name_state.update(cx, |s, cx| {
                        s.set_value("", window, cx);
                    });
                    this.playlist_editor = Some(PlaylistEditor::Create);
                    cx.notify();
                }))),
        );
        if let Some(editor) = self.playlist_editor {
            let label = match editor {
                PlaylistEditor::Create => "新列表名称",
                PlaylistEditor::Rename(_) => "重命名",
            };
            left = left.child(
                div().p_2().rounded(px(6.)).bg(GrooveTheme::surface())
                    .v_flex().gap_2()
                    .child(div().text_xs().text_color(GrooveTheme::text_dim()).child(label))
                    .child(
                        div().h(px(34.)).px_2().rounded(px(4.)).bg(GrooveTheme::bg_deep())
                            .flex().items_center()
                            .child(Input::new(&self.playlist_name_state).w_full()),
                    )
                    .child(
                        div().flex().gap_2()
                            .child(compact_chip("playlist-editor-ok", "确定", true, cx.listener(|this, _, _, cx| {
                                let value = this.playlist_name_state.read(cx).value().to_string();
                                this.commit_playlist_name(&value);
                                cx.notify();
                            })))
                            .child(compact_chip("playlist-editor-cancel", "取消", false, cx.listener(|this, _, _, cx| {
                                this.playlist_editor = None;
                                cx.notify();
                            }))),
                    ),
            );
        }
        left = left.child(
            div().flex_1().min_h(px(0.)).overflow_scrollbar().v_flex().gap_1()
                .children((0..self.config.playlists.len()).map(|i| {
                    let p = &self.config.playlists[i];
                    let active = self.selected_playlist == Some(i);
                    div().id(format!("playlist-sel-{i}")).w_full().h(px(42.))
                        .flex().items_center().gap_2().px_3().rounded(px(4.))
                        .bg(if active { GrooveTheme::accent().alpha(0.16) } else { GrooveTheme::panel().alpha(0.0) })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected_playlist = Some(i);
                            this.playlist_picker_open = false;
                            cx.notify();
                        }))
                        .child(ico(IconName::ListMusic, 15., if active { GrooveTheme::accent() } else { GrooveTheme::text_secondary() }))
                        .child(div().flex_1().min_w_0().text_sm().child(p.name.clone()))
                        .child(div().text_xs().text_color(GrooveTheme::text_dim()).child(format!("{}", p.track_paths.len())))
                        .child(
                            div().id(format!("playlist-rename-{i}")).px_1()
                                .text_xs().text_color(GrooveTheme::text_dim())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let _ = this.playlist_name_state.update(cx, |s, cx| {
                                        s.set_value(this.config.playlists.get(i).map(|p| p.name.clone()).unwrap_or_default(), window, cx);
                                    });
                                    this.playlist_editor = Some(PlaylistEditor::Rename(i));
                                    cx.notify();
                                }))
                                .child("✎"),
                        )
                        .child(
                            div().id(format!("playlist-delete-{i}")).px_1()
                                .text_xs().text_color(GrooveTheme::text_dim())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if i < this.config.playlists.len() {
                                        this.config.playlists.remove(i);
                                        this.save_config();
                                    }
                                    this.selected_playlist = match this.selected_playlist {
                                        Some(sel) if sel == i => None,
                                        Some(sel) if sel > i => Some(sel - 1),
                                        other => other,
                                    };
                                    if this.playlist_editor == Some(PlaylistEditor::Rename(i)) {
                                        this.playlist_editor = None;
                                    }
                                    cx.notify();
                                }))
                                .child("×"),
                        )
                })),
        );
        root = root.child(left);

        // --- Right column: selected playlist contents ---
        let Some(idx) = self.selected_playlist.filter(|i| *i < self.config.playlists.len()) else {
            return root.child(
                div().flex_1().v_flex().items_center().justify_center().gap_3()
                    .child(div().text_xl().font_bold().child("选择一个播放列表"))
                    .child(div().text_sm().text_color(GrooveTheme::text_secondary())
                        .child("在左侧新建或选择播放列表，然后添加歌曲即可按列表顺序播放。")),
            ).into_any_element();
        };
        let name = self.config.playlists[idx].name.clone();
        let ids = std::rc::Rc::new(self.playlist_ids(idx));
        let entity = cx.entity();

        let mut right = div().flex_1().min_w_0().h_full().v_flex().pt_6();
        right = right.child(
            div().h(px(92.)).flex_shrink_0().flex().items_end().justify_between().gap_4()
                .child(div().v_flex().gap_1().min_w_0()
                    .child(div().text_xs().text_color(GrooveTheme::accent_hover()).child("播放列表"))
                    .child(div().text_2xl().font_bold().child(name))
                    .child(div().text_xs().text_color(GrooveTheme::text_dim())
                        .child(format!("{} 首歌曲", ids.len()))))
                .child(div().flex().items_center().gap_2().pb_1()
                    .child(choice_chip("playlist-play-all", "播放全部", true, {
                        let ids = (*ids).clone();
                        cx.listener(move |this, _, _, cx| {
                            if let Some(first) = ids.first().copied() {
                                this.play_at_in(first, ids.clone(), cx);
                            }
                        })
                    }))
                    .child(choice_chip("playlist-toggle-picker", "添加歌曲", false, cx.listener(|this, _, _, cx| {
                        this.playlist_picker_open = !this.playlist_picker_open;
                        cx.notify();
                    })))),
        );

        if self.playlist_picker_open {
            let picker_query = self.playlist_picker_state.read(cx).value().to_string().to_lowercase();
            let candidates: Vec<usize> = self.library.tracks.iter().enumerate()
                .filter(|(_, t)| picker_query.is_empty() || t.search_text.contains(&picker_query))
                .map(|(i, _)| i)
                .collect();
            let candidates_rc = std::rc::Rc::new(candidates);
            let e = entity.clone();
            right = right.child(
                div().h(px(240.)).flex_shrink_0().rounded(px(6.)).bg(GrooveTheme::surface())
                    .v_flex().p_3().gap_2()
                    .child(
                        div().h(px(32.)).px_2().rounded(px(4.)).bg(GrooveTheme::bg_deep())
                            .flex().items_center()
                            .child(Input::new(&self.playlist_picker_state).w_full()),
                    )
                    .child(
                        uniform_list("playlist-picker", candidates_rc.len(), {
                            let candidates_rc = candidates_rc.clone();
                            let e = e.clone();
                            move |range, _, app| {
                                let this = e.read(app);
                                range.filter_map(|row| candidates_rc.get(row).copied().map(|tid| {
                                    let t = &this.library.tracks[tid];
                                    let path = t.path.to_string_lossy().to_string();
                                    let in_list = this.config.playlists.get(idx)
                                        .is_some_and(|p| p.track_paths.contains(&path));
                                    div().id(format!("picker-{tid}")).h(px(34.))
                                        .flex().items_center().gap_3().px_2()
                                        .child(div().flex_1().min_w_0().text_sm()
                                            .child(format!("{} — {}", t.display_title(), t.display_artist())))
                                        .child(div().id(format!("picker-add-{tid}"))
                                            .text_xs().text_color(GrooveTheme::accent())
                                            .cursor_pointer()
                                            .on_click({
                                                let e = e.clone();
                                                move |_, _, app| {
                                                    e.update(app, |this, cx| {
                                                        this.config.playlist_add(idx, &[path.clone()]);
                                                        this.save_config();
                                                        cx.notify();
                                                    });
                                                }
                                            })
                                            .child(if in_list { "已添加" } else { "+ 添加" }))
                                })).collect()
                            }
                        }).flex_1().min_h(px(0.))
                    ),
            );
        }

        let count = ids.len();
        right = right.child(
            uniform_list("playlist-tracks", count, {
                let ids = ids.clone();
                let entity = entity.clone();
                move |range, _, app| {
                    let this = entity.read(app);
                    range.filter_map(|row| ids.get(row).copied().map(|tid| {
                        let t = &this.library.tracks[tid];
                        let active = this.current == Some(tid);
                        let path = t.path.to_string_lossy().to_string();
                        let ids_vec = (*ids).clone();
                        let e = entity.clone();
                        div().id(format!("pl-row-{row}")).h(px(44.))
                            .flex().items_center().gap_4().px_3().rounded(px(3.))
                            .bg(if active { GrooveTheme::surface_hover() } else { GrooveTheme::panel().alpha(0.0) })
                            .child(
                                div().id(format!("pl-play-{row}")).flex_1().min_w_0()
                                    .flex().items_center().gap_4().cursor_pointer()
                                    .on_click(move |_, _, app| {
                                        let ids_vec = ids_vec.clone();
                                        e.update(app, |this, cx| this.play_at_in(tid, ids_vec, cx));
                                    })
                                    .child(div().w(px(28.)).text_xs().text_color(
                                        if active { GrooveTheme::accent() } else { GrooveTheme::text_dim() })
                                        .child(if active && this.playing { "▶".into() } else { format!("{}", row + 1) }))
                                    .child(div().flex_1().min_w_0().text_sm().child(t.display_title().to_string()))
                                    .child(div().w(px(200.)).text_xs().text_color(GrooveTheme::text_secondary())
                                        .child(t.display_artist().to_string()))
                                    .child(div().w(px(56.)).text_xs().text_right().text_color(GrooveTheme::text_dim())
                                        .child(t.duration_text())),
                            )
                            .child(
                                div().id(format!("pl-remove-{row}")).px_2()
                                    .text_xs().text_color(GrooveTheme::text_dim()).cursor_pointer()
                                    .on_click({
                                        let e = entity.clone();
                                        move |_, _, app| {
                                            e.update(app, |this, cx| {
                                                this.config.playlist_remove(idx, &path);
                                                this.save_config();
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .child("×"),
                            )
                    })).collect()
                }
            }).flex_1().min_h(px(0.)).track_scroll(&self.playlist_scroll),
        );
        root.child(right).into_any_element()
    }

    fn placeholder_view(&self, title: &str, desc: &str, cx: &mut Context<Self>) -> impl IntoElement {
        div().flex_1().min_w_0().h_full().v_flex().items_center().justify_center().gap_4().px_10()
            .child(div().text_2xl().font_bold().child(title.to_string()))
            .child(div().text_sm().text_color(GrooveTheme::text_secondary()).child(desc.to_string()))
            .child(choice_chip("placeholder-go-library", "去我的音乐", true, cx.listener(|this, _, _, cx| {
                this.nav = NavItem::MyMusic;
                cx.notify();
            })))
    }

    /// Album detail page — cover-tinted header, metadata, action buttons and a
    /// compact multi-column track table, mirroring Groove's album view (#5/#2).
    fn album_view(&self, album_id: usize, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let album = self.library.albums.iter().find(|a| a.id == album_id);
        let Some(album) = album else { return self.library_view(window, cx).into_any_element(); };
        let cfg = &self.config.library;
        let ids: Vec<usize> = album.track_ids.clone();
        let year_text = album.year.map(|y| y.to_string()).unwrap_or_default();
        let first_track = ids.first().copied();

        div().flex_1().min_w_0().h_full().v_flex().pb_4()
            // Cover-tinted header.
            .child(
                div().relative().w_full().h(px(250.)).flex_shrink_0()
                    .overflow_hidden()
                    .when(cfg.cover_tinted_header, |this| {
                        this.when_some(album.cover.clone(), |this, p| {
                            this.child(img(p.as_path()).absolute().inset_0().size_full().object_fit(ObjectFit::Cover).opacity(0.55))
                        })
                    })
                    .child(div().absolute().inset_0().bg(linear_gradient(
                        270., linear_color_stop(hsla(0., 0., 0., 0.05), 0.),
                        linear_color_stop(hsla(0., 0., 0., 0.85), 1.))))
                    .child(
                        div().absolute().bottom_6().left_8().right_8().flex().items_end().gap_6()
                            .child(
                                div().w(px(172.)).h(px(172.)).rounded(px(4.)).overflow_hidden()
                                    .flex_shrink_0().bg(GrooveTheme::surface())
                                    .when_some(album.cover.clone(), |this, p| {
                                        this.child(img(p.as_path()).size_full().object_fit(ObjectFit::Cover))
                                    }),
                            )
                            .child(
                                div().v_flex().gap_2().min_w_0()
                                    .child(div().text_xs().text_color(GrooveTheme::accent_hover()).child("专辑"))
                                    .child(div().text_3xl().font_bold().child(album.title.clone()))
                                    .child(div().text_sm().text_color(GrooveTheme::text_secondary())
                                        .child(format!("{} · {}{}", album.artist, year_text,
                                            if year_text.is_empty() { String::new() } else { format!(" · {} 首歌曲", ids.len()) })))
                                    .child(
                                        div().flex().items_center().gap_3().pt_2()
                                            .child(
                                                div().id("album-play").h(px(34.)).px_4().flex().items_center().gap_2()
                                                    .rounded_full().bg(GrooveTheme::accent()).cursor_pointer()
                                                    .on_click(cx.listener({
                                                        let ids = ids.clone();
                                                        move |this, _, _, cx| {
                                                            if let Some(id) = first_track {
                                                                this.play_at_in(id, ids.clone(), cx);
                                                            }
                                                        }
                                                    }))
                                                    .child(ico(IconName::Play, 15., GrooveTheme::on_accent()))
                                                    .child(div().text_sm().text_color(GrooveTheme::on_accent()).child("播放")),
                                            )
                                            .child(ibtn("album-shuffle", IconName::Shuffle, cx.listener({
                                                let ids = ids.clone();
                                                move |this, _, _, cx| {
                                                    if !this.shuffle { this.toggle_shuffle(cx); }
                                                    if !ids.is_empty() {
                                                        let pick = ids[(rand_u64() as usize) % ids.len()];
                                                        this.play_at_in(pick, ids.clone(), cx);
                                                    }
                                                }
                                            })))
                                            .child(ibtn("album-back", IconName::ChevronLeft, cx.listener(|this, _, _, cx| {
                                                this.selected_album = None; cx.notify();
                                            }))),
                                    ),
                            ),
                    ),
            )
            .child(
                div().px_8().pt_4().v_flex().flex_1().min_h(px(0.))
                    // Column header.
                    .child(
                        div().h(px(32.)).flex_shrink_0().flex().items_center().gap_4().px_3()
                            .border_b_1().border_color(GrooveTheme::border())
                            .child(div().w(px(28.)).text_xs().text_color(GrooveTheme::text_dim()).child("#"))
                            .child(div().w(px(36.)))
                            .child(div().flex_1().text_xs().text_color(GrooveTheme::text_dim()).child("标题"))
                            .when(cfg.show_album_column, |this| this.child(div().w(px(180.)).text_xs().text_color(GrooveTheme::text_dim()).child("专辑")))
                            .when(cfg.show_year_column, |this| this.child(div().w(px(60.)).text_xs().text_color(GrooveTheme::text_dim()).child("年份")))
                            .child(div().w(px(56.)).text_xs().text_right().text_color(GrooveTheme::text_dim()).child("时长")),
                    )
                    .child({
                        let ids_rc = std::rc::Rc::new(ids.clone());
                        let entity = cx.entity();
                        let count = ids_rc.len();
                        uniform_list("album-song-list", count, {
                            let ids_rc = ids_rc.clone();
                            let entity = entity.clone();
                            move |range, _window, app| {
                                let this = entity.read(app);
                                range
                                    .filter_map(|row| ids_rc.get(row).map(|tid| this.album_row(row, *tid, &ids_rc, &entity)))
                                    .collect()
                            }
                        })
                        .flex_1()
                        .min_h(px(0.))
                        .track_scroll(&self.album_list_scroll)
                    }),
            )
            .into_any_element()
    }


    /// One song-table row. Shared by the virtualized library list; only
    /// visible rows are built each frame.
    fn song_row(&self, row: usize, tid: usize, ids: &std::rc::Rc<Vec<usize>>, entity: &Entity<Self>) -> Stateful<Div> {
        let cfg = &self.config.library;
        let t = &self.library.tracks[tid];
        let active = self.current == Some(tid);
        let click_entity = entity.clone();
        let ids = ids.clone();
        div().id(format!("song-{}", tid)).h(px(cfg.song_row_height)).flex().items_center()
            .gap_4().px_3().rounded(px(4.))
            .bg(if active { GrooveTheme::surface_hover() } else { GrooveTheme::panel().alpha(0.0) })
            .cursor_pointer()
            .on_click(move |_, _, app| {
                let ids = (*ids).clone();
                click_entity.update(app, |this, cx| this.play_at_in(tid, ids, cx));
            })
            .child(div().w(px(24.)).text_xs()
                .text_color(if active { GrooveTheme::accent() } else { GrooveTheme::text_dim() })
                .child(if active && self.playing { "▶".into() } else { format!("{}", row + 1) }))
            .when(cfg.show_cover_in_rows, |this| this.child(
                div().w(px(36.)).h(px(36.)).rounded(px(3.)).overflow_hidden().bg(GrooveTheme::surface())
                    .when_some(t.cover.clone(), |this, p| this.child(img(p.as_path()).size_full().object_fit(ObjectFit::Cover)))))
            .child(div().w(px(240.)).flex().items_center().gap_2().min_w_0()
                .child(div().text_sm().child(t.display_title().to_string()))
                .when(self.config.playback.show_quality_badges, |this| {
                    this.when_some(t.quality_badge(), |this, badge| {
                        this.child(div().px_1().rounded(px(2.)).border_1()
                            .border_color(GrooveTheme::accent().alpha(0.6))
                            .text_xs().text_color(GrooveTheme::accent())
                            .child(badge))
                    })
                }))
            .child(div().w(px(160.)).text_xs().text_color(GrooveTheme::text_secondary()).child(t.display_artist().to_string()))
            .when(cfg.show_album_column, |this| this.child(div().flex_1().text_xs().text_color(GrooveTheme::text_dim()).child(t.display_album().to_string())))
            .when(cfg.show_year_column, |this| this.child(div().w(px(50.)).text_xs().text_color(GrooveTheme::text_dim()).child(t.year.map(|y| y.to_string()).unwrap_or_default())))
            .child(div().text_xs().text_color(GrooveTheme::text_dim()).child(t.duration_text()))
            .child(
                div().id(format!("song-add-playlist-{}", tid)).pl_2()
                    .text_xs().text_color(GrooveTheme::text_dim()).cursor_pointer()
                    .on_click({
                        let entity = entity.clone();
                        move |_, _, app| {
                            entity.update(app, |this, cx| {
                                match this.selected_playlist {
                                    Some(i) if i < this.config.playlists.len() => {
                                        let path = this.library.tracks[tid].path.to_string_lossy().to_string();
                                        let added = this.config.playlist_add(i, &[path]);
                                        this.save_config();
                                        this.notice = Some(if added > 0 {
                                            format!("已加入播放列表「{}」", this.config.playlists[i].name)
                                        } else {
                                            "这首歌已在播放列表中".into()
                                        });
                                    }
                                    _ => {
                                        this.nav = NavItem::Playlists;
                                        this.notice = Some("请先在「播放列表」新建或选择一个列表".into());
                                    }
                                }
                                cx.notify();
                            });
                        }
                    })
                    .child("+"),
            )
    }

    /// One queue-drawer row (virtualized).
    fn queue_row(&self, row: usize, tid: usize, ids: &std::rc::Rc<Vec<usize>>, entity: &Entity<Self>) -> Stateful<Div> {
        let t = &self.library.tracks[tid];
        let active = self.current == Some(tid);
        let entity = entity.clone();
        let ids = ids.clone();
        div()
            .id(format!("queue-{}", tid))
            .h(px(54.))
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .rounded(px(4.))
            .bg(if active { GrooveTheme::surface_hover() } else { GrooveTheme::panel_solid() })
            .cursor_pointer()
            .on_click(move |_, _, app| {
                let ids = (*ids).clone();
                entity.update(app, |this, cx| this.play_at_in(tid, ids, cx));
            })
            .child(
                div().w(px(18.)).text_xs()
                    .text_color(if active { GrooveTheme::accent() } else { GrooveTheme::text_dim() })
                    .child(if active && self.playing { "▶".to_string() } else { format!("{}", row + 1) }),
            )
            .child(
                div().w(px(40.)).h(px(40.)).rounded(px(3.)).overflow_hidden().bg(GrooveTheme::surface())
                    .when_some(t.cover.clone(), |this, p| {
                        this.child(img(p.as_path()).size_full().object_fit(ObjectFit::Cover))
                    }),
            )
            .child(
                div().flex_1().min_w_0().v_flex().gap_1()
                    .child(div().text_sm().child(t.display_title().to_string()))
                    .child(div().text_xs().text_color(GrooveTheme::text_dim()).child(t.display_artist().to_string())),
            )
            .child(div().text_xs().text_color(GrooveTheme::text_dim()).child(t.duration_text()))
    }

    /// One album-detail row (virtualized).
    fn album_row(&self, row: usize, tid: usize, ids: &std::rc::Rc<Vec<usize>>, entity: &Entity<Self>) -> Stateful<Div> {
        let cfg = &self.config.library;
        let t = &self.library.tracks[tid];
        let active = self.current == Some(tid);
        let entity = entity.clone();
        let ids = ids.clone();
        div().id(format!("album-song-{}", tid))
            .h(px(cfg.song_row_height)).flex().items_center().gap_4().px_3()
            .rounded(px(3.))
            .bg(if active { GrooveTheme::surface_hover() } else { GrooveTheme::panel().alpha(0.0) })
            .cursor_pointer()
            .on_click(move |_, _, app| {
                let ids = (*ids).clone();
                entity.update(app, |this, cx| this.play_at_in(tid, ids, cx));
            })
            .child(div().w(px(28.)).text_xs().text_color(if active { GrooveTheme::accent() } else { GrooveTheme::text_dim() })
                .child(if active && self.playing { "▶".into() } else { format!("{}", row + 1) }))
            .when(cfg.show_cover_in_rows, |this| this.child(
                div().w(px(36.)).h(px(36.)).rounded(px(3.)).overflow_hidden().bg(GrooveTheme::surface())
                    .when_some(t.cover.clone(), |this, p| this.child(img(p.as_path()).size_full().object_fit(ObjectFit::Cover)))))
            .child(div().flex_1().min_w_0().text_sm().child(t.display_title().to_string()))
            .when(cfg.show_album_column, |this| this.child(div().w(px(180.)).text_xs().text_color(GrooveTheme::text_secondary()).child(t.display_album().to_string())))
            .when(cfg.show_year_column, |this| this.child(div().w(px(60.)).text_xs().text_color(GrooveTheme::text_dim()).child(t.year.map(|y| y.to_string()).unwrap_or_default())))
            .child(div().w(px(56.)).text_xs().text_right().text_color(GrooveTheme::text_dim()).child(t.duration_text()))
    }

    fn library_view(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ids = self.visible_tracks();
        let cfg = self.config.library.clone();
        let query = self.query.trim().to_lowercase();
        let albums: Vec<_> = if query.is_empty() {
            self.library.albums.iter().collect()
        } else {
            self.library.albums.iter().filter(|a| {
                format!("{} {}", a.title, a.artist).to_lowercase().contains(&query)
            }).collect()
        };
        // Virtualized album grid: derive column count from the actual window
        // and sidebar width, then render only visible rows via uniform_list.
        let sidebar_w = if self.sidebar_collapsed {
            self.config.sidebar.width_collapsed
        } else {
            self.config.sidebar.width_expanded
        };
        let avail = (window.viewport_size().width - px(sidebar_w) - px(64.)).max(px(240.));
        let gap = 20.;
        let tile = cfg.album_tile_size;
        let cols = (((avail.as_f32() + gap) / (tile + gap)).floor() as usize).clamp(1, 12);
        let row_h = tile + 66.;
        let grid_rows = (albums.len() + cols - 1) / cols;

        // The song table is virtualized with its own scroll region, so
        // the page itself no longer scrolls: hero + album grid live in a
        // capped scroll area above it (full height when the song list is
        // hidden). Rendering 10k rows every poll tick used to stutter.
        let mut root = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .v_flex()
            .px_8()
            .pb_4();
        let mut top = div()
            .id("groove-main-scroll")
            .overflow_scrollbar()
            .v_flex()
            .when(cfg.show_song_list, |this| this.max_h(px(430.)).flex_shrink_0())
            .when(!cfg.show_song_list, |this| this.flex_1().min_h(px(0.)));

        if self.library.tracks.is_empty() {
            if self.scanning {
                return root.child(
                    div().flex_1().v_flex().items_center().justify_center().gap_3()
                        .child(div().text_xl().font_bold().child("正在扫描音乐库…"))
                        .child(div().text_sm().text_color(GrooveTheme::text_secondary())
                            .child("大音乐库首次扫描需要一点时间，界面可以正常操作。")),
                );
            }
            return root
                .child(div().flex_1().v_flex().items_center().justify_center().gap_3()
                    .child(div().text_xl().font_bold().child("还没有音乐"))
                    .child(div().text_sm().text_color(GrooveTheme::text_secondary())
                        .child("把音乐文件夹拖到程序图标上打开，或把音乐放进 ~/Music（Windows 为 %USERPROFILE%\\Music）后重新扫描。"))
                    .child(div().text_xs().text_color(GrooveTheme::text_dim())
                        .child(format!("当前扫描目录：{}", self.dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join("；"))))
                    .child(choice_chip("empty-rescan", "重新扫描", true, cx.listener(|this, _, _, cx| this.rescan(cx)))));
        }

        // Hero header with cover-tinted gradient.
        if cfg.show_hero {
            top = top.child(
                div().h(px(230.)).w_full().flex_shrink_0().rounded(px(8.))
                    .overflow_hidden().relative().bg(GrooveTheme::surface())
                    .when(cfg.cover_tinted_header, |this| {
                        this.when_some(albums.first().and_then(|a| a.cover.clone()), |this, p| {
                            this.child(img(p.as_path()).absolute().inset_0().size_full().object_fit(ObjectFit::Cover).opacity(0.55))
                        })
                    })
                    .child(div().absolute().inset_0().bg(linear_gradient(270.,
                        linear_color_stop(hsla(0., 0., 0., 0.), 0.),
                        linear_color_stop(hsla(0., 0., 0., 0.85), 1.))))
                    .child(div().absolute().bottom_6().left_8().v_flex().gap_1()
                        .child(div().text_xs().text_color(GrooveTheme::accent_hover()).child("你的音乐"))
                        .child(div().text_3xl().font_bold().child(self.nav.label()))
                        .child(div().text_sm().text_color(GrooveTheme::text_secondary())
                            .child(format!("{} 张专辑 · {} 首歌曲", self.library.albums.len(), self.library.tracks.len())))),
            );
        }

        // Album grid (virtualized row-by-row: only visible tiles are built).
        if cfg.show_album_grid && !albums.is_empty() {
            let albums_rc = std::rc::Rc::new(albums.into_iter().cloned().collect::<Vec<_>>());
            let entity = cx.entity();
            top = top.child(section_title("专辑")).child(
                uniform_list("album-grid", grid_rows, {
                    let albums_rc = albums_rc.clone();
                    let entity = entity.clone();
                    move |range, _, app| {
                        range.filter_map(|row| {
                            let start = row * cols;
                            if start >= albums_rc.len() { return None; }
                            let visible = albums_rc.iter().skip(start).take(cols);
                            Some(
                                div().id(format!("album-row-{row}")).h(px(row_h))
                                    .flex().gap_5().pb_4()
                                    .children(visible.map(|album| {
                                        let cover = album.cover.clone();
                                        let album_id = album.id;
                                        let e = entity.clone();
                                        div().id(format!("album-{}", album_id))
                                            .w(px(tile)).v_flex().gap_2()
                                            .cursor_pointer()
                                            .on_click(move |_, _, app| {
                                                e.update(app, |this, cx| {
                                                    this.selected_album = Some(album_id);
                                                    cx.notify();
                                                });
                                            })
                                            .child(div().w(px(tile)).h(px(tile)).rounded(px(4.))
                                                .overflow_hidden().bg(GrooveTheme::surface())
                                                .when_some(cover, |this, p| this.child(
                                                    img(p.as_path()).size_full().object_fit(ObjectFit::Cover))))
                                            .child(div().text_sm().font_medium().child(album.title.clone()))
                                            .child(div().text_xs().text_color(GrooveTheme::text_dim())
                                                .child(album.artist.clone()))
                                    })),
                            )
                        }).collect()
                    }
                })
                .h(px((grid_rows as f32 * row_h).min(372.)))
                .track_scroll(&self.album_grid_scroll),
            );
        }

        root = root.child(top);
        // Song table (virtualized: only visible rows are built).
        if cfg.show_song_list {
            let ids_rc = std::rc::Rc::new(ids.clone());
            let entity = cx.entity();
            let count = ids_rc.len();
            root = root.child(section_title("歌曲")).child(
                uniform_list("song-list", count, {
                    let ids_rc = ids_rc.clone();
                    let entity = entity.clone();
                    move |range, _window, app| {
                        let this = entity.read(app);
                        range
                            .filter_map(|row| ids_rc.get(row).map(|tid| this.song_row(row, *tid, &ids_rc, &entity)))
                            .collect()
                    }
                })
                .flex_1()
                .min_h(px(0.))
                .track_scroll(&self.song_list_scroll),
            );
        }
        root
    }

    /// Floating equalizer panel — 5 vertical band sliders, a live frequency
    /// response curve, preamp, presets and an on/off switch.
    fn equalizer_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let snap = self.eq_snapshot;
        // Sample the response curve across 20 Hz .. 20 kHz on a log axis.
        let points: Vec<(f32, f32)> = (0..=48)
            .map(|i| {
                let t = i as f32 / 48.0;
                let freq = 20.0 * 1000f32.powf(t);
                let db = eq::response_db(&snap, freq, 48000.0).clamp(-18.0, 18.0);
                (t, db)
            })
            .collect();

        div()
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(px(360.))
            .bg(GrooveTheme::panel_solid())
            .border_l_1()
            .border_color(GrooveTheme::border())
            .v_flex()
            // Header
            .child(
                div()
                    .h(px(60.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .px_5()
                    .gap_2()
                    .child(div().flex_1().text_base().font_semibold().child("均衡器"))
                    .child(
                        div().text_xs().text_color(GrooveTheme::text_dim())
                            .child(self.config.equalizer.preset.clone()),
                    )
                    .child(ibtn("eq-close", IconName::X, cx.listener(|this, _, _, cx| {
                        this.eq_open = false;
                        cx.notify();
                    }))),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .min_w_0()
                    .w_full()
                    .v_flex()
                    .gap_4()
                    .px_5()
                    .pb_6()
                    // Enable + reset row
                    .child(
                        div().flex().items_center().justify_between()
                            .child(div().text_sm().child("启用均衡器"))
                            .child(div().flex().items_center().gap_3()
                                .child(ibtn_c("eq-reset", IconName::RotateCcw,
                                    GrooveTheme::text_secondary(), cx.listener(|this, _, window, cx| {
                                        this.reset_eq(window, cx);
                                    })))
                                .child(toggle_chip("eq-enable", snap.enabled, cx.listener(|this, _, _, cx| {
                                    this.toggle_eq(cx);
                                })))),
                    )
                    // Preset chips
                    .child(
                        div().v_flex().gap_2()
                            .child(div().text_xs().text_color(GrooveTheme::text_dim()).child("预设"))
                            .child(
                                div().w_full().flex().gap_1().flex_wrap()
                                    .children(EqualizerConfig::PRESETS.iter().map(|p| {
                                        let name = *p;
                                        let active = self.config.equalizer.preset == name;
                                        compact_chip(format!("eq-panel-{}", name), name, active,
                                            cx.listener(move |this, _, window, cx| {
                                                this.apply_eq_preset(name, window, cx);
                                            }))
                                    })),
                            ),
                    )
                    // Response curve display
                    .child(div().text_xs().text_color(GrooveTheme::text_dim()).child("频率响应"))
                    .child(self.eq_response_curve(&points, snap.enabled))
                    // Band sliders
                    .child(div().text_xs().text_color(GrooveTheme::text_dim()).child("频段增益 (dB)"))
                    .child(
                        div().w_full().flex_shrink_0().flex().justify_between().gap_1()
                            .children((0..5).map(|i| {
                                let value = snap.bands[i];
                                div().w(px(52.)).flex().flex_col().items_center().gap_2()
                                    .child(div().text_xs().font_medium()
                                        .text_color(if value.abs() < 0.1 { GrooveTheme::text_dim() } else { GrooveTheme::accent() })
                                        .child(format!("{:+.1}", value)))
                                    .child(
                                        Slider::new(&self.eq_band_states[i])
                                            .vertical()
                                            .w(px(20.))
                                            .h(px(120.)),
                                    )
                                    .child(div().text_xs().text_color(GrooveTheme::text_dim())
                                        .child(EQ_LABELS[i]))
                                    .child(div().text_xs().text_color(GrooveTheme::text_dim())
                                        .child(format_hz(EQ_FREQUENCIES[i])))
                            })),
                    )
                    // Preamp
                    .child(
                        div().v_flex().gap_2().pt_2()
                            .child(div().flex().items_center().justify_between()
                                .child(div().text_sm().child("前置放大"))
                                .child(div().text_xs()
                                    .text_color(if snap.preamp.abs() < 0.1 { GrooveTheme::text_dim() } else { GrooveTheme::accent() })
                                    .child(format!("{:+.1} dB", snap.preamp))))
                            .child(Slider::new(&self.eq_preamp_state).w_full().h(px(6.))),
                    ),
            )
    }

    /// Draw the EQ frequency-response curve as a row of thin vertical bars.
    /// Each bar's height/position encodes the dB gain at that frequency.
    fn eq_response_curve(&self, points: &[(f32, f32)], enabled: bool) -> impl IntoElement {
        let h = 90.0_f32;
        div()
            .relative()
            .h(px(h))
            .flex_shrink_0()
            .w_full()
            .rounded(px(4.))
            .bg(GrooveTheme::surface())
            .border_1()
            .border_color(GrooveTheme::border())
            .overflow_hidden()
            // Center reference line (0 dB)
            .child(
                div().absolute().left_0().right_0()
                    .top(px(h / 2.0))
                    .h(px(1.0))
                    .bg(GrooveTheme::border()),
            )
            .children(points.iter().enumerate().map(|(i, (_, db))| {
                // 49 bars spread across the panel's ~320px inner width.
                let x = 6.0 + i as f32 * 6.5;
                let bar_h = (db.abs() / 18.0) * (h / 2.0);
                let top = if *db >= 0.0 { h / 2.0 - bar_h } else { h / 2.0 };
                let color = if !enabled {
                    GrooveTheme::text_dim().alpha(0.4)
                } else if *db >= 0.0 {
                    GrooveTheme::accent()
                } else {
                    GrooveTheme::accent().alpha(0.5)
                };
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(top))
                    .w(px(3.0))
                    .h(px(bar_h.max(1.0)))
                    .rounded(px(1.5))
                    .bg(color)
            }))
    }

    /// Right-side queue drawer.
    fn queue_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ids = self.nav_ids();
        div()
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(px(380.))
            .bg(GrooveTheme::panel_solid())
            .border_l_1()
            .border_color(GrooveTheme::border())
            .v_flex()
            .child(
                div()
                    .h(px(60.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .px_5()
                    .gap_2()
                    .child(div().flex_1().text_base().font_semibold().child("播放队列"))
                    .child(div().text_xs().text_color(GrooveTheme::text_dim()).child(format!("{} 首", ids.len())))
                    .child(ibtn("queue-close", IconName::X, cx.listener(|this, _, _, cx| {
                        this.queue_open = false;
                        cx.notify();
                    }))),
            )
            .child({
                let ids_rc = std::rc::Rc::new(ids.clone());
                let entity = cx.entity();
                let count = ids_rc.len();
                uniform_list("queue-list", count, {
                    let ids_rc = ids_rc.clone();
                    let entity = entity.clone();
                    move |range, _window, app| {
                        let this = entity.read(app);
                        range
                            .filter_map(|row| ids_rc.get(row).map(|tid| this.queue_row(row, *tid, &ids_rc, &entity)))
                            .collect()
                    }
                })
                .flex_1()
                .min_h(px(0.))
                .px_2()
                .pb_4()
                .track_scroll(&self.queue_scroll)
            })
    }

    fn player_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let track = self.current.and_then(|i| self.library.tracks.get(i));
        let s = self.control_scale;
        div()
            .h(px(96.))
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(GrooveTheme::panel())
            .child(
                div().h(px(12.)).px_4().flex().items_center()
                    .child(Slider::new(&self.progress_state).w_full().h(px(4.))),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .px_5()
                    .gap_4()
                    .child(
                        div().id("bar-cover").w(px(56.)).h(px(56.)).rounded(px(3.)).overflow_hidden()
                            .bg(GrooveTheme::surface()).cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.current.is_some() { this.now_playing = true; cx.notify(); }
                            }))
                            .when_some(track.and_then(|t| t.cover.clone()), |this, p| {
                                this.child(img(p.as_path()).size_full().object_fit(ObjectFit::Cover))
                            }),
                    )
                    .child(
                        div()
                            .id("bar-title")
                            .w(px(220.))
                            .min_w_0()
                            .v_flex()
                            .gap_1()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.current.is_some() { this.now_playing = true; cx.notify(); }
                            }))
                            .child(div().flex().items_center().gap_2().min_w_0()
                                .child(div().flex_1().min_w_0().truncate().text_sm().font_medium().child(track.map(|t| t.display_title().to_string()).unwrap_or_else(|| "未在播放".into())))
                                .when(self.config.playback.show_quality_badges, |this| {
                                    this.when_some(track.and_then(|t| t.quality_badge()), |this, badge| {
                                        this.child(div().flex_shrink_0().px_1().rounded(px(2.)).border_1()
                                            .border_color(GrooveTheme::accent().alpha(0.6))
                                            .text_xs().text_color(GrooveTheme::accent())
                                            .child(badge))
                                    })
                                }))
                            .child(div().flex().items_center().gap_2().min_w_0()
                                .when_some(self.plugin_badge.clone(), |this, (_, badge)| {
                                    // Display-truncated: a long badge must not
                                    // push the artist name out of the column.
                                    this.child(div().flex_shrink_0().px_1().rounded(px(2.)).bg(GrooveTheme::accent().alpha(0.18))
                                        .text_xs().text_color(GrooveTheme::accent())
                                        .child(truncate_chars(&badge, 12)))
                                })
                                .child(div().flex_1().min_w_0().truncate().text_xs().text_color(GrooveTheme::text_secondary()).child(
                                    self.notice.clone().unwrap_or_else(|| track.map(|t| t.display_artist().to_string()).unwrap_or_default()),
                                ))),
                    )
                    .child(div().flex_1())
                    .child(self.transport(cx, s))
                    .child(div().flex_1())
                    .child(div().text_xs().text_color(GrooveTheme::text_dim()).child(format!(
                        "{} / {}",
                        model::format_duration(self.position),
                        track.map(|t| t.duration_text()).unwrap_or_else(|| "0:00".into()),
                    )))
                    .child(Slider::new(&self.volume_state).w(px(100.)).h(px(4.)))
                    .child(ibtn_c("eq-toggle", IconName::AudioLines,
                        if self.eq_snapshot.enabled { GrooveTheme::accent() } else { GrooveTheme::text_secondary() },
                        cx.listener(|this, _, _, cx| {
                            this.eq_open = !this.eq_open;
                            if this.eq_open { this.queue_open = false; }
                            cx.notify();
                        })))
                    .when(self.config.show_queue, |this| this.child(
                        ibtn("queue", IconName::ListMusic, cx.listener(|this, _, _, cx| {
                            this.toggle_queue(cx);
                        })),
                    ))
                    .child(ibtn("now-playing", IconName::Maximize2, cx.listener(|this, _, _, cx| {
                        this.now_playing = !this.now_playing;
                        cx.notify();
                    })))
                    .child(ibtn("mini", IconName::PanelBottom, cx.listener(|this, _, window, cx| {
                        this.toggle_mini(window, cx);
                    }))),
            )
    }

    /// Shared transport controls (shuffle / prev / play / next / repeat).
    fn transport(&self, cx: &mut Context<Self>, s: f32) -> impl IntoElement {
        let big = 44. * s;
        let icon_sz = 18. * s;
        div().flex().items_center().gap_2()
            .child(ibtn_c("shuffle", IconName::Shuffle, if self.shuffle { GrooveTheme::accent() } else { GrooveTheme::text_secondary() }, cx.listener(|this, _, _, cx| {
                this.toggle_shuffle(cx);
            })))
            .child(ibtn("prev", IconName::SkipBack, cx.listener(|this, _, _, cx| this.back(cx))))
            .child(
                div().w(px(big)).h(px(big)).flex().items_center().justify_center()
                    .rounded_full().bg(GrooveTheme::accent()).id("play-pause").cursor_pointer()
                    .hover(|sty| sty.bg(GrooveTheme::accent_hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx)))
                    .child(ico(if self.playing { IconName::Pause } else { IconName::Play }, icon_sz, GrooveTheme::on_accent())),
            )
            .child(ibtn("next", IconName::SkipForward, cx.listener(|this, _, _, cx| this.advance(false, cx))))
            .child(ibtn_c("repeat", if self.repeat == RepeatMode::One { IconName::Repeat1 } else { IconName::Repeat },
                if self.repeat != RepeatMode::Off { GrooveTheme::accent() } else { GrooveTheme::text_secondary() },
                cx.listener(|this, _, _, cx| this.cycle_repeat(cx))))
    }

    fn now_playing_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let track = self.current.and_then(|i| self.library.tracks.get(i));
        let cover = track.and_then(|t| t.cover.clone());
        let blur = track.and_then(|t| t.cover_blur.clone());
        let s = self.control_scale;

        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(GrooveTheme::bg_deep())
            .when(self.config.now_playing.show_blurred_backdrop, |this| {
                this.when_some(blur, |this, p| {
                    this.child(img(p.as_path()).absolute().inset_0().size_full().object_fit(ObjectFit::Cover).opacity(0.75))
                })
            })
            .child(div().absolute().inset_0().bg(rgba(0x00000099)))
            .child(
                div()
                    .relative()
                    .size_full()
                    .v_flex()
                    .child(
                        div().absolute().top_4().right_5().flex().gap_2()
                            .child(ibtn("np-layout", IconName::LayoutDashboard, cx.listener(|this, _, _, cx| {
                                this.np_layout = match this.np_layout {
                                    NowPlayingLayout::Centered => NowPlayingLayout::Lyrics,
                                    NowPlayingLayout::Lyrics => NowPlayingLayout::Centered,
                                };
                                this.save_config(); cx.notify();
                            })))
                            .when(self.config.now_playing.show_queue_button, |this| this.child(
                                ibtn("np-queue", IconName::ListMusic, cx.listener(|this, _, _, cx| {
                                    this.toggle_queue(cx);
                                })),
                            ))
                            .child(ibtn("np-mini", IconName::PanelBottom, cx.listener(|this, _, window, cx| {
                                this.toggle_mini(window, cx);
                            })))
                            .when(self.config.now_playing.show_fullscreen_button, |this| this.child(
                                ibtn("minimize", IconName::Minimize2, cx.listener(|this, _, _, cx| {
                                    this.now_playing = false; cx.notify();
                                })),
                            )),
                    )
                    .child(
                        if self.np_layout == NowPlayingLayout::Centered || !self.config.now_playing.show_lyrics {
                            self.np_centered(cx, track, cover, s).into_any_element()
                        } else {
                            self.np_lyrics(cx, track, cover, s).into_any_element()
                        },
                    ),
            )
    }

    fn np_centered(
        &self,
        cx: &mut Context<Self>,
        track: Option<&model::Track>,
        cover: Option<PathBuf>,
        s: f32,
    ) -> impl IntoElement {
        let title = track.map(|t| t.display_title().to_string()).unwrap_or_else(|| "未在播放".into());
        let artist = track.map(|t| t.display_artist().to_string()).unwrap_or_default();
        div()
            .flex_1()
            .min_h(px(0.))
            .v_flex()
            .items_center()
            .justify_center()
            .gap_6()
            .child(
                div().w(px(260.)).h(px(260.)).rounded(px(8.)).overflow_hidden().bg(GrooveTheme::surface())
                    .when_some(cover, |this, p| this.child(img(p.as_path()).size_full().object_fit(ObjectFit::Cover))),
            )
            .child(
                div().v_flex().items_center().gap_2()
                    .child(div().text_2xl().font_bold().child(title))
                    .child(div().text_base().text_color(GrooveTheme::text_secondary()).child(artist))
                    .child(self.np_plugin_info(true)),
            )
            .child(self.np_transport(cx, s))
    }

    fn np_lyrics(
        &self,
        cx: &mut Context<Self>,
        track: Option<&model::Track>,
        cover: Option<PathBuf>,
        s: f32,
    ) -> impl IntoElement {
        let title = track.map(|t| t.display_title().to_string()).unwrap_or_else(|| "未在播放".into());
        let artist = track.map(|t| t.display_artist().to_string()).unwrap_or_default();
        let active = track.and_then(|t| t.lyric_index_at(self.position));
        let lyrics: Vec<(usize, String)> = track
            .map(|t| t.lyrics.iter().enumerate().map(|(i, l)| (i, l.text.clone())).collect())
            .unwrap_or_default();

        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .items_center()
            .px_16()
            .gap(px(56.))
            // cover on the left
            .child(
                div().w(px(380.)).h(px(380.)).flex_shrink_0().rounded(px(10.)).overflow_hidden()
                    .bg(GrooveTheme::surface())
                    .when_some(cover, |this, p| this.child(img(p.as_path()).size_full().object_fit(ObjectFit::Cover))),
            )
            // lyrics on the right
            .child(
                div().flex_1().min_w_0().h(px(520.)).v_flex().gap_4()
                    .child(
                        div().v_flex().gap_1()
                            .child(div().text_3xl().font_bold().child(title))
                            .child(div().text_base().text_color(GrooveTheme::text_secondary()).child(artist))
                            .child(self.np_plugin_info(false)),
                    )
                    .child(
                        div().flex_1().min_h(px(0.)).id("lyrics-scroll")
                            .overflow_y_scroll().track_scroll(&self.lyrics_scroll)
                            .v_flex().gap_3().pt_4().pb_10()
                            .children(lyrics.into_iter().map(|(i, text)| {
                                let on = active == Some(i);
                                div()
                                    .text_base()
                                    .font_medium()
                                    .py_1()
                                    .text_color(if on { GrooveTheme::accent_hover() } else { GrooveTheme::text_secondary() })
                                    .opacity(if on { 1.0 } else { 0.65 })
                                    .child(text)
                            })),
                    )
                    .child(self.np_transport(cx, s)),
            )
    }

    /// Plugin-provided extra info under the artist (secondary, optional).
    /// `centered` matches the centered layout; the lyrics layout keeps it
    /// left-aligned with the title/artist above it.
    fn np_plugin_info(&self, centered: bool) -> impl IntoElement {
        let info = if self.config.now_playing.show_plugin_info {
            self.plugin_np_info.as_ref()
                .filter(|(idx, _)| Some(*idx) == self.current)
                .map(|(_, info)| info.clone())
        } else { None };
        match info {
            Some(info) => div().v_flex().gap_1().max_w(px(560.))
                .when(centered, |this| this.items_center())
                .when(!info.text.is_empty(), |this| this.child(
                    div().max_w(px(560.)).text_xs().text_color(GrooveTheme::text_dim())
                        .when(centered, |this| this.text_center())
                        .child(info.text.clone())))
                .when(!info.tags.is_empty(), |this| this.child(
                    div().flex().flex_wrap().gap_1()
                        .when(centered, |this| this.justify_center())
                        .children(info.tags.iter().map(|tag| {
                            div().px_1().rounded(px(2.)).border_1()
                                .border_color(GrooveTheme::accent().alpha(0.6))
                                .text_xs().text_color(GrooveTheme::accent())
                                .child(tag.clone())
                        }))))
                .into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn np_transport(&self, cx: &mut Context<Self>, s: f32) -> impl IntoElement {
        if !self.config.now_playing.show_transport {
            return div().into_any_element();
        }
        let big = 56. * s;
        let icon_sz = 22. * s;
        // Slider's root is flex_1() (flex-basis 0) + w_full(), so a bare
        // Slider::new(..).w(px(..)) in a shrink-wrap row collapses to just
        // its thumb — the row must have a definite width (progress), or the
        // slider must sit in a fixed-width shrink-0 box (volume).
        div().v_flex().items_center().gap_5().w_full()
            .child(div().flex().items_center().gap_3().w_full().max_w(px(480.))
                .child(div().flex_shrink_0().text_xs().text_color(GrooveTheme::text_secondary()).child(model::format_duration(self.position)))
                .child(div().flex_1().min_w_0().flex()
                    .child(Slider::new(&self.progress_state).w_full().h(px(6.))))
                .child(div().flex_shrink_0().text_xs().text_color(GrooveTheme::text_secondary()).child(
                    self.current.and_then(|i| self.library.tracks.get(i)).map(|t| t.duration_text()).unwrap_or_else(|| "0:00".into()),
                )))
            .when(self.config.now_playing.show_volume, |this| this.child(
                div().flex().items_center().gap_2()
                    .child(div().text_xs().text_color(GrooveTheme::text_secondary()).child("音量"))
                    .child(div().w(px(140.)).flex_shrink_0().flex()
                        .child(Slider::new(&self.volume_state).w_full().h(px(4.)))),
            ))
            .child(
                div().flex().items_center().gap_8()
                    .child(ibtn_c("np-shuffle", IconName::Shuffle, if self.shuffle { GrooveTheme::accent() } else { GrooveTheme::text_secondary() }, cx.listener(|this, _, _, cx| {
                        this.toggle_shuffle(cx);
                    })))
                    .child(ibtn("np-prev", IconName::SkipBack, cx.listener(|this, _, _, cx| this.back(cx))))
                    .child(
                        div().w(px(big)).h(px(big)).flex().items_center().justify_center()
                            .rounded_full().bg(GrooveTheme::accent()).id("np-play").cursor_pointer()
                            .hover(|sty| sty.bg(GrooveTheme::accent_hover()))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx)))
                            .child(ico(if self.playing { IconName::Pause } else { IconName::Play }, icon_sz, GrooveTheme::on_accent())),
                    )
                    .child(ibtn("np-next", IconName::SkipForward, cx.listener(|this, _, _, cx| this.advance(false, cx))))
                    .child(ibtn_c("np-repeat", if self.repeat == RepeatMode::One { IconName::Repeat1 } else { IconName::Repeat },
                        if self.repeat != RepeatMode::Off { GrooveTheme::accent() } else { GrooveTheme::text_secondary() },
                        cx.listener(|this, _, _, cx| this.cycle_repeat(cx)))),
            )
            .into_any_element()
    }

    /// Mini-player dispatcher. The Groove concept art shows four looks:
    /// two landscape (cover card / minimal) and two square (cover + controls
    /// below / full-bleed blurred cover with floating controls).
    fn render_mini(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.mini_style {
            MiniStyle::CoverCard => self.mini_cover_card(cx),
            MiniStyle::Minimal => self.mini_minimal(cx),
            MiniStyle::SquareCover => self.mini_square_cover(cx),
            MiniStyle::Floating => self.mini_floating(cx),
        }
    }

    /// Shared root for all mini layouts: action bindings + acrylic backdrop.
    fn mini_root(&self, cx: &mut Context<Self>, blurred: bool) -> Div {
        let track = self.current.and_then(|i| self.library.tracks.get(i));
        let root = div()
            .size_full()
            .relative()
            .rounded(px(12.))
            .overflow_hidden()
            .font_family(".SystemUIFont")
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.add_dirs(paths.paths(), cx);
            }))
            .on_action(cx.listener(|this, _: &PlayPause, window, cx| {
                // Space typed into the search box is text, not play/pause.
                if !this.search_state.read(cx).focus_handle(cx).is_focused(window) {
                    this.toggle_play(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTrack, window, cx| {
                if !this.search_state.read(cx).focus_handle(cx).is_focused(window) {
                    this.advance(false, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PrevTrack, window, cx| {
                if !this.search_state.read(cx).focus_handle(cx).is_focused(window) {
                    this.back(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleShuffle, _, cx| { this.toggle_shuffle(cx); }))
            .on_action(cx.listener(|this, _: &CycleRepeat, _, cx| this.cycle_repeat(cx)))
            .on_action(cx.listener(|this, _: &ToggleMini, window, cx| this.toggle_mini(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleMiniStyle, window, cx| this.toggle_mini_style(window, cx)));
        if blurred {
            root.when_some(track.and_then(|t| t.cover_blur.clone()), |this, p| {
                this.child(div().absolute().inset_0()
                    .child(img(p.as_path()).size_full().object_fit(ObjectFit::Cover)))
            })
            .child(div().absolute().inset_0().bg(rgba(0x0b0b10c4)))
            .child(div().absolute().inset_0().bg(GrooveTheme::accent().alpha(0.16)))
        } else {
            root.bg(GrooveTheme::panel_solid())
        }
    }

    /// Small helper: switch-style + restore buttons (top-right of any layout).
    fn mini_top_buttons(&self, cx: &mut Context<Self>, color: Hsla) -> AnyElement {
        div().flex().gap_1()
            .child(ibtn_c("mini-style", IconName::LayoutDashboard, color,
                cx.listener(|this, _, window, cx| this.toggle_mini_style(window, cx))))
            .child(ibtn_c("mini-restore", IconName::Maximize2, color,
                cx.listener(|this, _, window, cx| this.toggle_mini(window, cx))))
            .into_any_element()
    }

    /// Shared transport row: repeat · prev · big play · next · shuffle.
    /// `ring` draws the outlined play button used by the square layouts.
    fn mini_transport(&self, cx: &mut Context<Self>, ring: bool) -> AnyElement {
        // The square-cover layout puts transport on the themed panel, which
        // is white in light mode — white-on-white controls were invisible.
        let on_light_panel = ring && !GrooveTheme::is_dark()
            && self.mini_style == MiniStyle::SquareCover;
        let white: Hsla = if on_light_panel { GrooveTheme::text() } else { rgb(0xffffff).into() };
        let white_dim: Hsla = if on_light_panel {
            GrooveTheme::text_secondary()
        } else {
            rgba(0xffffffbf).into()
        };
        let play = if ring {
            div().w(px(46.)).h(px(46.)).flex().items_center().justify_center()
                .rounded_full().border_1().border_color(white)
                .bg(if on_light_panel { GrooveTheme::surface() } else { rgba(0xffffff1a).into() })
                .id("mini-play").cursor_pointer()
                .hover(|s| s.bg(rgba(0xffffff33)))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx)))
                .child(ico(if self.playing { IconName::Pause } else { IconName::Play }, 20., white))
                .into_any_element()
        } else {
            div().w(px(42.)).h(px(42.)).flex().items_center().justify_center()
                .rounded_full().bg(GrooveTheme::accent())
                .border_1().border_color(rgba(0xffffff88))
                .id("mini-play").cursor_pointer()
                .hover(|s| s.bg(GrooveTheme::accent_hover()))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx)))
                .child(ico(if self.playing { IconName::Pause } else { IconName::Play }, 20., GrooveTheme::on_accent()))
                .into_any_element()
        };
        div().flex().items_center().justify_center().gap_2()
            .child(ibtn_c("mini-repeat",
                if self.repeat == RepeatMode::One { IconName::Repeat1 } else { IconName::Repeat },
                if self.repeat != RepeatMode::Off { white } else { white_dim },
                cx.listener(|this, _, _, cx| this.cycle_repeat(cx))))
            .child(ibtn_c("mini-prev", IconName::SkipBack, white,
                cx.listener(|this, _, _, cx| this.back(cx))))
            .child(play)
            .child(ibtn_c("mini-next", IconName::SkipForward, white,
                cx.listener(|this, _, _, cx| this.advance(false, cx))))
            .child(ibtn_c("mini-shuffle", IconName::Shuffle,
                if self.shuffle { white } else { white_dim },
                cx.listener(|this, _, _, cx| { this.toggle_shuffle(cx); })))
            .into_any_element()
    }

    /// Helper: draggable progress slider with time labels (mini layouts).
    fn mini_progress(&self, track_w: f32, _color: Hsla, dim: Hsla, pad_b: bool) -> AnyElement {
        let track = self.current.and_then(|i| self.library.tracks.get(i));
        let cur = model::format_duration(self.position);
        let end = track.map(|t| t.duration_text()).unwrap_or_else(|| "0:00".into());
        div().flex().items_center().justify_center().gap_2().px_4()
            .when(pad_b, |this| this.pb_3())
            .child(div().w(px(34.)).text_xs().text_color(dim).child(cur))
            .child(Slider::new(&self.progress_state).w(px(track_w)).h(px(4.)))
            .child(div().w(px(34.)).text_xs().text_right().text_color(dim).child(end))
            .into_any_element()
    }

    fn title_of(&self) -> String {
        self.current.and_then(|i| self.library.tracks.get(i)).map(|t| t.display_title().to_string())
            .unwrap_or_else(|| "未在播放".into())
    }
    fn artist_of(&self) -> String {
        self.current.and_then(|i| self.library.tracks.get(i)).map(|t| t.display_artist().to_string())
            .unwrap_or_default()
    }

    /// Style 1 — landscape cover card.
    fn mini_cover_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let track = self.current.and_then(|i| self.library.tracks.get(i));
        let white: Hsla = rgb(0xffffff).into();
        let white_dim: Hsla = rgba(0xffffffbf).into();
        self.mini_root(cx, true)
            .flex().flex_col().justify_between()
            .child(
                div().relative().flex().items_center().gap_3().px_4().pt_3()
                    .child(div().w(px(46.)).h(px(46.)).rounded(px(4.)).overflow_hidden().bg(rgba(0xffffff20))
                        .when_some(track.and_then(|t| t.cover.clone()), |this, p| {
                            this.child(img(p.as_path()).size_full().object_fit(ObjectFit::Cover))
                        }))
                    .child(div().flex_1().min_w_0().v_flex()
                        .child(div().text_sm().font_medium().text_color(white).child(self.title_of()))
                        .child(div().text_xs().text_color(white_dim).child(self.artist_of())))
                    .child(self.mini_top_buttons(cx, white)),
            )
            .child(self.mini_transport(cx, false))
            .child(self.mini_progress(296., white, white_dim, true))
            .into_any_element()
    }

    /// Style 2 — landscape minimal, title centered, no cover.
    fn mini_minimal(&self, cx: &mut Context<Self>) -> AnyElement {
        let white: Hsla = rgb(0xffffff).into();
        let white_dim: Hsla = rgba(0xffffffbf).into();
        self.mini_root(cx, true)
            .flex().flex_col().justify_between()
            .child(
                div().relative().flex().items_center().gap_3().px_4().pt_3()
                    .child(div().flex_1().min_w_0().v_flex().items_center()
                        .child(div().text_sm().font_medium().text_color(white).child(self.title_of()))
                        .child(div().text_xs().text_color(white_dim).child(self.artist_of())))
                    .child(self.mini_top_buttons(cx, white)),
            )
            .child(self.mini_transport(cx, false))
            .child(self.mini_progress(296., white, white_dim, true))
            .into_any_element()
    }

    /// Style 3 — square: large cover on top, progress over its bottom edge,
    /// title + transport controls on the acrylic panel below.
    fn mini_square_cover(&self, cx: &mut Context<Self>) -> AnyElement {
        let track = self.current.and_then(|i| self.library.tracks.get(i));
        let white: Hsla = rgb(0xffffff).into();
        let white_dim: Hsla = rgba(0xffffffbf).into();
        self.mini_root(cx, false)
            .flex().flex_col()
            // Large square cover + top-right buttons + progress overlay.
            .child(
                div().relative().w_full().h(px(336.)).flex_shrink_0()
                    .bg(GrooveTheme::surface())
                    .when_some(track.and_then(|t| t.cover.clone()), |this, p| {
                        this.child(img(p.as_path()).size_full().object_fit(ObjectFit::Cover))
                    })
                    .child(div().absolute().inset_0().bg(rgba(0x00000040)))
                    .child(div().absolute().top_2().right_2().child(self.mini_top_buttons(cx, white)))
                    .child(
                        div().absolute().bottom_0().left_0().right_0().pb_2().px_3()
                            .child(Slider::new(&self.progress_state).w_full().h(px(4.)))
                            .child(div().flex().justify_between().pt_1()
                                .child(div().text_xs().text_color(white_dim).child(model::format_duration(self.position)))
                                .child(div().text_xs().text_color(white_dim)
                                    .child(track.map(|t| t.duration_text()).unwrap_or_else(|| "0:00".into())))),
                    ),
            )
            // Info + controls below the cover.
            .child(
                div().flex_1().v_flex().items_center().justify_center().gap_3().px_4().py_2()
                    .child(div().text_base().font_medium().text_color(GrooveTheme::text()).child(self.title_of()))
                    .child(div().text_sm().text_color(GrooveTheme::text_secondary()).child(self.artist_of()))
                    .child(self.mini_transport(cx, true)),
            )
            .into_any_element()
    }

    /// Style 4 — square: full-bleed blurred cover, floating controls in the
    /// middle with an outlined play button, title below, progress at bottom.
    fn mini_floating(&self, cx: &mut Context<Self>) -> AnyElement {
        let white: Hsla = rgb(0xffffff).into();
        let white_dim: Hsla = rgba(0xffffffbf).into();
        self.mini_root(cx, true)
            .flex().flex_col().justify_center().items_center()
            .child(div().absolute().top_2().right_2().child(self.mini_top_buttons(cx, white)))
            .child(self.mini_transport(cx, true))
            .child(div().v_flex().items_center().gap_1().mt_4()
                .child(div().text_base().font_medium().text_color(white).child(self.title_of()))
                .child(div().text_sm().text_color(white_dim).child(self.artist_of())))
            .child(div().absolute().bottom_0().left_0().right_0()
                .child(self.mini_progress(280., white, white_dim, true)))
            .into_any_element()
    }

    /// Settings page: accent color, appearance, Now Playing layout, sidebar
    /// and control-button size.
    fn settings_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let cfg = self.config.clone();
        let appearance = setting_group("外观 / Appearance", div().v_flex().gap_2()
            .child(setting_row("模式 Mode", "浅色 / 深色 / 跟随系统", div().flex().gap_2()
                .child(choice_chip("mode-light", ThemeModeSetting::Light.label(), self.config.mode == ThemeModeSetting::Light, cx.listener(|this, _, _, cx| {
                    this.config.mode = ThemeModeSetting::Light;
                    this.clear_plugin_theme(None, cx);
                    this.save_config(); cx.notify();
                })))
                .child(choice_chip("mode-dark", ThemeModeSetting::Dark.label(), self.config.mode == ThemeModeSetting::Dark, cx.listener(|this, _, _, cx| {
                    this.config.mode = ThemeModeSetting::Dark;
                    this.clear_plugin_theme(None, cx);
                    this.save_config(); cx.notify();
                })))
                .child(choice_chip("mode-system", ThemeModeSetting::System.label(), self.config.mode == ThemeModeSetting::System, cx.listener(|this, _, window, cx| {
                    this.config.mode = ThemeModeSetting::System;
                    let dark = window.appearance() == WindowAppearance::Dark;
                    this.clear_plugin_theme(Some(dark), cx);
                    this.save_config(); cx.notify();
                })))
            ))
            .child(setting_row("强调色", "播放控件与高亮元素的颜色", div().flex().items_center().gap_4()
                .children(ACCENTS.iter().enumerate().map(|(i, (name, _, _))| {
                    let active = GrooveTheme::accent_index() == i;
                    let swatch = rgb_swatch(ACCENTS[i].1);
                    div().v_flex().items_center().gap_1()
                        .child(div().id(format!("accent-{}", i)).w(px(30.)).h(px(30.))
                            .flex().items_center().justify_center().rounded_full().bg(swatch)
                            .cursor_pointer().border_2()
                            .border_color(if active { GrooveTheme::text() } else { GrooveTheme::border() })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                GrooveTheme::set_accent(i);
                                let dark = window.appearance() == WindowAppearance::Dark;
                                this.clear_plugin_theme(Some(dark), cx);
                                this.save_config(); cx.notify();
                            }))
                            .when(active, |this| this.child(ico(IconName::Check, 15., GrooveTheme::on_accent()))))
                        .child(div().text_xs().text_color(if active { GrooveTheme::text() } else { GrooveTheme::text_dim() }).child(name.to_string()))
                }))
            ))
            .children(if self.plugin_themes.is_empty() { Vec::new() } else {
                vec![setting_row("插件主题", "由已启用的 theme 插件提供，点击真正应用；点上方强调色恢复内置",
                    div().flex().gap_2().flex_wrap()
                        .children(self.plugin_themes.iter().enumerate().map(|(i, theme)| {
                            let theme = theme.clone();
                            let active = cfg.plugin_theme == format!("{}:{}", theme.plugin_id, theme.name);
                            choice_chip(format!("theme-plugin-{i}"), truncate_chars(&theme.name, 16), active,
                                cx.listener(move |this, _, window, cx| {
                                    let dark = window.appearance() == WindowAppearance::Dark;
                                    this.apply_plugin_theme(&theme, Some(dark), cx);
                                    this.save_config();
                                    cx.notify();
                                }))
                        }))
                ).into_any_element()]
            })
            .child(setting_row("侧栏亚克力渐变", "侧栏后的原版风格渐变光晕", toggle_chip("cfg-acrylic", cfg.sidebar.acrylic, cx.listener(|this, _, _, cx| {
                this.config.sidebar.acrylic = !this.config.sidebar.acrylic; this.save_config(); cx.notify();
            }))))
            .child(setting_row("侧栏用户区", "侧栏底部显示音乐库信息", toggle_chip("cfg-user", cfg.sidebar.show_user_panel, cx.listener(|this, _, _, cx| {
                this.config.sidebar.show_user_panel = !this.config.sidebar.show_user_panel; this.save_config(); cx.notify();
            }))))
        );

        let navigation = setting_group("侧栏导航项 / Navigation", div().v_flex().gap_2()
            .child(div().text_xs().text_color(GrooveTheme::text_dim()).child("选择侧栏中显示的导航入口"))
            .child(nav_toggle("首页", cfg.sidebar.show_home, "nav-home", cx.listener(|this, _, _, cx| {
                this.config.sidebar.show_home = !this.config.sidebar.show_home; this.save_config(); cx.notify();
            })))
            .child(nav_toggle("我的音乐", cfg.sidebar.show_my_music, "nav-mymusic", cx.listener(|this, _, _, cx| {
                this.config.sidebar.show_my_music = !this.config.sidebar.show_my_music; this.save_config(); cx.notify();
            })))
            .child(nav_toggle("电台", cfg.sidebar.show_radio, "nav-radio", cx.listener(|this, _, _, cx| {
                this.config.sidebar.show_radio = !this.config.sidebar.show_radio; this.save_config(); cx.notify();
            })))
            .child(nav_toggle("浏览", cfg.sidebar.show_browse, "nav-browse", cx.listener(|this, _, _, cx| {
                this.config.sidebar.show_browse = !this.config.sidebar.show_browse; this.save_config(); cx.notify();
            })))
            .child(nav_toggle("播放列表", cfg.sidebar.show_playlists, "nav-playlists", cx.listener(|this, _, _, cx| {
                this.config.sidebar.show_playlists = !this.config.sidebar.show_playlists; this.save_config(); cx.notify();
            })))
            .child(nav_toggle("设置", cfg.sidebar.show_settings, "nav-settings", cx.listener(|this, _, _, cx| {
                this.config.sidebar.show_settings = !this.config.sidebar.show_settings; this.save_config(); cx.notify();
            })))
            .child(setting_row("侧栏宽度", "展开状态下的侧栏宽度", div().flex().gap_2()
                .child(choice_chip("sb-narrow", "窄", cfg.sidebar.width_expanded == 180., cx.listener(|this, _, _, cx| {
                    this.config.sidebar.width_expanded = 180.; this.save_config(); cx.notify();
                })))
                .child(choice_chip("sb-normal", "标准", cfg.sidebar.width_expanded == 226., cx.listener(|this, _, _, cx| {
                    this.config.sidebar.width_expanded = 226.; this.save_config(); cx.notify();
                })))
                .child(choice_chip("sb-wide", "宽", cfg.sidebar.width_expanded == 280., cx.listener(|this, _, _, cx| {
                    this.config.sidebar.width_expanded = 280.; this.save_config(); cx.notify();
                })))
            ))
        );

        let library = setting_group("音乐库 / Library", div().v_flex().gap_2()
            .child(setting_row("顶部横幅", "显示取色封面横幅", toggle_chip("lib-hero", cfg.library.show_hero, cx.listener(|this, _, _, cx| {
                this.config.library.show_hero = !this.config.library.show_hero; this.save_config(); cx.notify();
            }))))
            .child(setting_row("专辑网格", "显示专辑封面网格", toggle_chip("lib-grid", cfg.library.show_album_grid, cx.listener(|this, _, _, cx| {
                this.config.library.show_album_grid = !this.config.library.show_album_grid; this.save_config(); cx.notify();
            }))))
            .child(setting_row("歌曲列表", "显示歌曲表格", toggle_chip("lib-songs", cfg.library.show_song_list, cx.listener(|this, _, _, cx| {
                this.config.library.show_song_list = !this.config.library.show_song_list; this.save_config(); cx.notify();
            }))))
            .child(setting_row("封面取色头部", "专辑页使用封面主色渐变", toggle_chip("lib-tint", cfg.library.cover_tinted_header, cx.listener(|this, _, _, cx| {
                this.config.library.cover_tinted_header = !this.config.library.cover_tinted_header; this.save_config(); cx.notify();
            }))))
            .child(setting_row("封面尺寸", "专辑网格封面大小", div().flex().gap_2()
                .child(choice_chip("tile-s", "小", cfg.library.album_tile_size == 128., cx.listener(|this, _, _, cx| {
                    this.config.library.album_tile_size = 128.; this.save_config(); cx.notify();
                })))
                .child(choice_chip("tile-m", "标准", cfg.library.album_tile_size == 168., cx.listener(|this, _, _, cx| {
                    this.config.library.album_tile_size = 168.; this.save_config(); cx.notify();
                })))
                .child(choice_chip("tile-l", "大", cfg.library.album_tile_size == 216., cx.listener(|this, _, _, cx| {
                    this.config.library.album_tile_size = 216.; this.save_config(); cx.notify();
                })))
            ))
            .child(setting_row("行高", "歌曲列表行高", div().flex().gap_2()
                .child(choice_chip("row-s", "紧凑", cfg.library.song_row_height == 36., cx.listener(|this, _, _, cx| {
                    this.config.library.song_row_height = 36.; this.save_config(); cx.notify();
                })))
                .child(choice_chip("row-m", "标准", cfg.library.song_row_height == 46., cx.listener(|this, _, _, cx| {
                    this.config.library.song_row_height = 46.; this.save_config(); cx.notify();
                })))
                .child(choice_chip("row-l", "宽松", cfg.library.song_row_height == 58., cx.listener(|this, _, _, cx| {
                    this.config.library.song_row_height = 58.; this.save_config(); cx.notify();
                })))
            ))
            .child(setting_row("列表列", "自定义歌曲表格显示的列", div().flex().gap_2()
                .child(choice_chip("col-album", "专辑", cfg.library.show_album_column, cx.listener(|this, _, _, cx| {
                    this.config.library.show_album_column = !this.config.library.show_album_column; this.save_config(); cx.notify();
                })))
                .child(choice_chip("col-year", "年份", cfg.library.show_year_column, cx.listener(|this, _, _, cx| {
                    this.config.library.show_year_column = !this.config.library.show_year_column; this.save_config(); cx.notify();
                })))
                .child(choice_chip("col-cover", "封面", cfg.library.show_cover_in_rows, cx.listener(|this, _, _, cx| {
                    this.config.library.show_cover_in_rows = !this.config.library.show_cover_in_rows; this.save_config(); cx.notify();
                })))
            ))
        );

        let now_playing = setting_group("正在播放 / Now Playing", div().v_flex().gap_2()
            .child(setting_row("页面布局", "封面与歌词的排列方式", div().flex().gap_2()
                .child(choice_chip("np-centered", NowPlayingLayout::Centered.label(), self.np_layout == NowPlayingLayout::Centered, cx.listener(|this, _, _, cx| {
                    this.np_layout = NowPlayingLayout::Centered; this.save_config(); cx.notify();
                })))
                .child(choice_chip("np-lyrics", NowPlayingLayout::Lyrics.label(), self.np_layout == NowPlayingLayout::Lyrics, cx.listener(|this, _, _, cx| {
                    this.np_layout = NowPlayingLayout::Lyrics; this.save_config(); cx.notify();
                })))
            ))
            .child(setting_row("模糊封面背景", "正在播放页铺满模糊封面", toggle_chip("np-blur", cfg.now_playing.show_blurred_backdrop, cx.listener(|this, _, _, cx| {
                this.config.now_playing.show_blurred_backdrop = !this.config.now_playing.show_blurred_backdrop; this.save_config(); cx.notify();
            }))))
            .child(setting_row("歌词", "显示时间同步歌词", toggle_chip("np-lyr", cfg.now_playing.show_lyrics, cx.listener(|this, _, _, cx| {
                this.config.now_playing.show_lyrics = !this.config.now_playing.show_lyrics; this.save_config(); cx.notify();
            }))))
            .child(setting_row("插件附加信息", "正在播放页艺术家下方显示插件提供的文本/标签", toggle_chip("np-plugin-info", cfg.now_playing.show_plugin_info, cx.listener(|this, _, _, cx| {
                this.config.now_playing.show_plugin_info = !this.config.now_playing.show_plugin_info;
                if this.config.now_playing.show_plugin_info {
                    if let Some(index) = this.current {
                        this.plugin_ui_info(index, cx);
                    }
                }
                this.save_config(); cx.notify();
            }))))
            .child(setting_row("侧边栏", "收起后获得更大的浏览空间", div().flex().gap_2()
                .child(choice_chip("sidebar-open", "展开", !self.sidebar_collapsed, cx.listener(|this, _, _, cx| {
                    this.sidebar_collapsed = false; this.save_config(); cx.notify();
                })))
                .child(choice_chip("sidebar-closed", "收起", self.sidebar_collapsed, cx.listener(|this, _, _, cx| {
                    this.sidebar_collapsed = true; this.save_config(); cx.notify();
                })))
            ))
        );

        let controls = setting_group("播放控件 / Controls", div().v_flex().gap_2()
            .child(setting_row("按钮尺寸", "播放控制按钮的大小", div().flex().gap_2()
                .child(choice_chip("ctl-small", "小", self.control_scale == 0.85, cx.listener(|this, _, _, cx| {
                    this.control_scale = 0.85; this.save_config(); cx.notify();
                })))
                .child(choice_chip("ctl-medium", "标准", self.control_scale == 1.0, cx.listener(|this, _, _, cx| {
                    this.control_scale = 1.0; this.save_config(); cx.notify();
                })))
                .child(choice_chip("ctl-large", "大", self.control_scale == 1.2, cx.listener(|this, _, _, cx| {
                    this.control_scale = 1.2; this.save_config(); cx.notify();
                })))
            ))
            .child(setting_row("迷你播放器", "将窗口收起为小窗", div().flex().gap_2()
                .child(choice_chip("mini-enable", "收起为小窗", false, cx.listener(|this, _, window, cx| {
                    this.toggle_mini(window, cx);
                })))
            ))
            .child(setting_row("小窗样式", "概念图中的四种外观", div().flex().gap_2().flex_wrap()
                .child(choice_chip("mini-card", MiniStyle::CoverCard.label(), self.mini_style == MiniStyle::CoverCard, cx.listener(|this, _, window, cx| {
                    this.set_mini_style(MiniStyle::CoverCard, window, cx); this.save_config();
                })))
                .child(choice_chip("mini-min", MiniStyle::Minimal.label(), self.mini_style == MiniStyle::Minimal, cx.listener(|this, _, window, cx| {
                    this.set_mini_style(MiniStyle::Minimal, window, cx); this.save_config();
                })))
                .child(choice_chip("mini-square", MiniStyle::SquareCover.label(), self.mini_style == MiniStyle::SquareCover, cx.listener(|this, _, window, cx| {
                    this.set_mini_style(MiniStyle::SquareCover, window, cx); this.save_config();
                })))
                .child(choice_chip("mini-float", MiniStyle::Floating.label(), self.mini_style == MiniStyle::Floating, cx.listener(|this, _, window, cx| {
                    this.set_mini_style(MiniStyle::Floating, window, cx); this.save_config();
                })))
            ))
        );

        let equalizer = setting_group("均衡器 / Equalizer", div().v_flex().gap_2()
            .child(setting_row("启用均衡器", "5 段图示均衡器 · 实时作用于音频（原版 Groove 功能）", toggle_chip("eq-enable", cfg.equalizer.enabled, cx.listener(|this, _, _, cx| {
                this.toggle_eq(cx);
            }))))
            .child(setting_row("预设", "11 种预设，可在均衡器面板中微调每一段", div().flex().gap_2().flex_wrap()
                .children(EqualizerConfig::PRESETS.iter().map(|p| {
                    let name = *p;
                    let active = cfg.equalizer.preset == name;
                    choice_chip(format!("eq-{}", name), name, active, cx.listener(move |this, _, window, cx| {
                        this.apply_eq_preset(name, window, cx);
                    }))
                }))
            ))
            .children(if self.plugin_eq_presets.is_empty() { Vec::new() } else {
                vec![setting_row("插件预设", "由已启用的 eq-preset 插件提供，点击真正应用到均衡器",
                    div().flex().gap_2().flex_wrap()
                        .children(self.plugin_eq_presets.iter().enumerate().map(|(i, preset)| {
                            let preset = preset.clone();
                            let active = cfg.equalizer.preset
                                == format!("插件:{}:{}", preset.plugin_id, preset.name);
                            choice_chip(format!("eq-plugin-{i}"), truncate_chars(&preset.name, 16), active,
                                cx.listener(move |this, _, window, cx| {
                                    this.apply_plugin_eq_preset(&preset, window, cx);
                                }))
                        }))
                ).into_any_element()]
            })
            .child(setting_row("详细调节", "频段滑块 · 前置放大 · 实时频率响应曲线", choice_chip("eq-open-panel", "打开均衡器面板", false, cx.listener(|this, _, _, cx| {
                this.eq_open = true; this.queue_open = false; cx.notify();
            }))))
            .child(div().text_xs().text_color(GrooveTheme::text_dim())
                .child(format!("当前增益  {} · 前置 {:+.1} dB · 快捷键 Ctrl+E",
                    ["LOW", "LOW MID", "MID", "MID HIGH", "HIGH"].iter()
                        .zip(cfg.equalizer.bands.iter())
                        .map(|(label, g)| format!("{} {:+.0}", label, g))
                        .collect::<Vec<_>>().join(" / "),
                    cfg.equalizer.preamp)))
        );

        let current_track = self.current.and_then(|i| self.library.tracks.get(i));
        let playback = setting_group("播放 / Playback", div().v_flex().gap_2()
            .child(setting_row("音质标签", "列表与播放栏显示 Hi-Res / FLAC 小标签", toggle_chip("pb-badges", cfg.playback.show_quality_badges, cx.listener(|this, _, _, cx| {
                this.config.playback.show_quality_badges = !this.config.playback.show_quality_badges; this.save_config(); cx.notify();
            }))))
            .child(setting_row("记住播放状态", "音量、随机、循环、上次歌曲与进度重启恢复（暂停状态）", toggle_chip("pb-remember", cfg.playback.remember_playback, cx.listener(|this, _, _, cx| {
                this.config.playback.remember_playback = !this.config.playback.remember_playback;
                this.save_config(); cx.notify();
            }))))
            .child(setting_row("音乐文件夹", "启动时扫描的目录（命令行传入优先）", div().v_flex().gap_1()
                .children(self.dirs.iter().map(|d| div().text_xs().text_color(GrooveTheme::text_secondary()).child(d.display().to_string())))
                .child(choice_chip("pb-rescan", "重新扫描", false, cx.listener(|this, _, _, cx| this.rescan(cx))))))
        );

        let debug = setting_group("调试信息 / Debug", div().v_flex().gap_1()
            .child(debug_row("版本", format!("groove-rs {}", env!("CARGO_PKG_VERSION"))))
            .child(debug_row("音乐库", format!("{} 首歌曲 · {} 张专辑", self.library.tracks.len(), self.library.albums.len())))
            .child(debug_row("音频引擎", if self.audio.is_some() { "rodio 已初始化".into() } else { "不可用（无输出设备）".into() }))
            .child(debug_row("播放状态", format!("{} · 队列 {} 首 · 音量 {:.0}%",
                if self.playing { "播放中" } else { "已暂停" }, self.nav_ids().len(), self.volume * 100.0)))
            .child(debug_row("当前歌曲", current_track.map(|t| format!("{} - {}", t.display_title(), t.display_artist())).unwrap_or_else(|| "无".into())))
            .child(debug_row("格式信息", current_track.map(|t| t.quality_text()).unwrap_or_else(|| "-".into())))
            .child(debug_row("元数据来源", current_track.map(|t| {
                if t.genre.trim().is_empty() { t.metadata_source.clone() }
                else { format!("{} · 流派 {}", t.metadata_source, t.genre) }
            }).unwrap_or_else(|| "-".into())))
            .child(debug_row("歌词来源", current_track.map(|t| t.lyrics_source.clone()).unwrap_or_else(|| "-".into())))
            .child(debug_row("文件路径", current_track.map(|t| t.path.display().to_string()).unwrap_or_else(|| "-".into())))
            .child(debug_row("配置文件", Config::path().display().to_string()))
            .child(debug_row("封面缓存", std::env::temp_dir().join("groove-rs-covers").display().to_string()))
            .child(debug_row("日志", format!("{} · {}",
                std::env::temp_dir().join("groove-rs-startup.log").display(),
                std::env::temp_dir().join("groove-rs-crash.log").display())))
            .child(debug_row("插件最近失败", plugin::last_failure()
                .map(|f| format!("{f}（详见 {}）", plugin::failure_log_path().display()))
                .unwrap_or_else(|| "无".into())))
        );

        let plugins = setting_group("插件 / Plugins", div().v_flex().gap_2()
            .child(div().text_xs().text_color(GrooveTheme::text_dim())
                .child(format!("进程外插件：把插件目录放进 {}（或在配置 plugins.search_paths 添加路径），重启后在此启用。插件默认禁用。", Config::plugins_dir().display())))
            .children(if self.plugins.is_empty() {
                vec![div().text_sm().text_color(GrooveTheme::text_secondary()).child("未发现插件").into_any_element()]
            } else {
                self.plugins.iter().map(|plug| {
                    let id = plug.manifest.id.clone();
                    let enabled = cfg.plugins.enabled.contains(&id);
                    setting_row(
                        &format!("{} {}", plug.manifest.name, plug.manifest.version),
                        &format!("{} · {}{}", plug.manifest.capability_labels(), plug.manifest.author,
                            if plug.manifest.description.is_empty() { String::new() } else { format!(" · {}", plug.manifest.description) }),
                        toggle_chip(&format!("plugin-{id}"), enabled, cx.listener(move |this, _, window, cx| {
                            let on = !this.config.plugins.enabled.contains(&id);
                            plugin::set_enabled(&mut this.config.plugins.enabled, &id, on);
                            if !on {
                                this.plugin_eq_presets.retain(|p| p.plugin_id != id);
                                this.plugin_themes.retain(|t| t.plugin_id != id);
                                if this.config.plugin_theme.starts_with(&format!("{id}:")) {
                                    let dark = window.appearance() == WindowAppearance::Dark;
                                    this.clear_plugin_theme(Some(dark), cx);
                                }
                                if this.plugin_np_info.as_ref().map(|(_, i)| i.plugin_id == id).unwrap_or(false) {
                                    this.plugin_np_info = None;
                                }
                                if this.plugin_badge.as_ref().map(|(bid, _)| bid == &id).unwrap_or(false) {
                                    this.plugin_badge = None;
                                }
                            }
                            this.save_config();
                            this.refresh_plugin_eq_presets(cx);
                            // Badge / now-playing info for the track already
                            // playing: fetch on enable (and re-fetch on
                            // disable so another plugin can take over).
                            if let Some(index) = this.current {
                                this.plugin_ui_info(index, cx);
                            }
                            cx.notify();
                        })),
                    ).into_any_element()
                }).collect()
            })
            .children(self.plugin_errors.iter().map(|e| {
                div().text_xs().text_color(GrooveTheme::text_dim()).child(format!("⚠ {e}")).into_any_element()
            }))
        );

        div().flex_1().min_w_0().h_full().id("settings-scroll")
            .overflow_scrollbar().v_flex().px_10().pb_10()
            .child(div().pt_8().pb_2().text_2xl().font_bold().child("设置"))
            .child(div().pb_6().text_sm().text_color(GrooveTheme::text_dim()).child("个性化你的 Groove 音乐体验 · 所有更改自动保存"))
            .child(appearance)
            .child(navigation)
            .child(library)
            .child(now_playing)
            .child(controls)
            .child(equalizer)
            .child(playback)
            .child(debug)
            .child(plugins)
            .into_any_element()
    }
}

/// Truncate to at most `max` chars for display, with an ellipsis.
fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max).collect();
        out.push('…');
        out
    }
}

fn debug_row(label: &str, value: String) -> impl IntoElement {
    div().w_full().flex().items_start().gap_4().py_1()
        .child(div().w(px(90.)).flex_shrink_0().text_xs().text_color(GrooveTheme::text_dim()).child(label.to_string()))
        .child(div().flex_1().min_w_0().text_xs().text_color(GrooveTheme::text_secondary()).child(value))
}

fn rgb_swatch(hex: u32) -> Hsla {
    gpui_kit::rgb(hex).into()
}

fn setting_group(title: &str, body: impl IntoElement) -> impl IntoElement {
    div()
        .w_full()
        .mb_5()
        .rounded(px(8.))
        .bg(GrooveTheme::panel())
        .border_1()
        .border_color(GrooveTheme::border())
        .p_5()
        .v_flex()
        .gap_4()
        .child(div().text_base().font_semibold().child(title.to_string()))
        .child(body)
}

fn setting_row(label: &str, desc: &str, control: impl IntoElement) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_4()
        .py_2()
        .child(div().w(px(200.)).flex_shrink_0().v_flex().gap_1()
            .child(div().text_sm().child(label.to_string()))
            .child(div().text_xs().text_color(GrooveTheme::text_dim()).child(desc.to_string())))
        .child(control)
}

fn choice_chip(
    id: impl Into<String>,
    label: impl Into<String>,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let id = id.into();
    let label = label.into();
    div()
        .id(id)
        .h(px(34.))
        .px_4()
        .flex()
        .items_center()
        .rounded(px(5.))
        .bg(if active { GrooveTheme::accent() } else { GrooveTheme::surface() })
        .text_color(if active { GrooveTheme::on_accent() } else { GrooveTheme::text_secondary() })
        .cursor_pointer()
        .on_click(on_click)
        .child(div().text_sm().child(label))
}

/// Compact chip used in tight panels (e.g. EQ presets).
fn compact_chip(
    id: impl Into<String>,
    label: impl Into<String>,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let id = id.into();
    let label = label.into();
    div()
        .id(id)
        .h(px(26.))
        .px_2()
        .flex()
        .items_center()
        .rounded(px(4.))
        .bg(if active { GrooveTheme::accent() } else { GrooveTheme::surface() })
        .text_color(if active { GrooveTheme::on_accent() } else { GrooveTheme::text_secondary() })
        .cursor_pointer()
        .on_click(on_click)
        .child(div().text_xs().child(label))
}

/// On/off pill toggle used for boolean settings.
fn toggle_chip(
    id: &str,
    on: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div().id(id.to_string()).flex().items_center().gap_2().cursor_pointer()
        .on_click(on_click)
        .child(
            div().w(px(38.)).h(px(20.)).rounded_full().p(px(2.))
                .bg(if on { GrooveTheme::accent() } else { GrooveTheme::surface_hover() })
                .child(div().w(px(16.)).h(px(16.)).rounded_full().bg(rgb(0xffffff))
                    .when(on, |this| this.ml(px(18.)))),
        )
        .child(div().text_xs().text_color(GrooveTheme::text_secondary())
            .child(if on { "开" } else { "关" }))
}

/// A row for a single sidebar navigation toggle.
fn nav_toggle(
    label: &str,
    on: bool,
    id: &str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div().w_full().flex().items_center().justify_between().py_1()
        .child(div().text_sm().child(label.to_string()))
        .child(toggle_chip(id, on, on_click))
}

/// Small button used for size presets.
fn size_chip(
    id: impl Into<String>,
    label: impl Into<String>,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    choice_chip(id, label, active, on_click)
}

fn section_title(text: &str) -> impl IntoElement {
    div().w_full().pt_6().pb_1().text_lg().font_semibold().child(text.to_string())
}

/// Format an EQ band center frequency in a compact, human friendly way.
fn format_hz(hz: f32) -> String {
    if hz >= 1000.0 {
        let k = hz / 1000.0;
        if (k - k.round()).abs() < 0.05 { format!("{:.0}k", k) } else { format!("{:.1}k", k) }
    } else {
        format!("{:.0}", hz)
    }
}

