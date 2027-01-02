//! System media keys / now-playing integration.
//!
//! Windows: SystemMediaTransportControls (SMTC) bound to the main window
//! via `ISystemMediaTransportControlsInterop::GetForWindow`, so keyboard
//! media keys and the system media flyout control playback and show the
//! current title/artist/album/cover. Button presses arrive on a channel
//! and are drained by the UI poll loop, keeping all playback state changes
//! on the UI thread (no double-triggering with the in-app controls: Play
//! only resumes when paused, Pause only pauses when playing).
//!
//! Linux: MPRIS2 (`org.mpris.MediaPlayer2.groove-rs`) over D-Bus via zbus,
//! exposing Play/Pause/Stop/Next/Previous/PlayPause and pushing track
//! metadata + playback status to the desktop media controls.
//!
//! Other platforms: a no-op stub with the same API, so call sites stay
//! platform-agnostic.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaCommand {
    Play,
    Pause,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Toggle,
    Next,
    Previous,
    Stop,
}

/// Snapshot pushed to the OS. Compared against the last pushed value so
/// the 200 ms UI poll does not spam the OS with identical updates.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaState {
    pub has_track: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover: Option<PathBuf>,
}

/// Decide whether `next` differs enough from `last` to push to the OS.
pub fn state_changed(last: &Option<MediaState>, next: &MediaState) -> bool {
    last.as_ref() != Some(next)
}

/// Map a raw SMTC button code to a command. Values are
/// `SystemMediaTransportControlsButton`: Play=0, Pause=1, Stop=2,
/// Record=3, FastForward=4, Rewind=5, Next=6, Previous=7,
/// ChannelUp=8, ChannelDown=9.
pub fn command_for_button(code: i32) -> Option<MediaCommand> {
    match code {
        0 => Some(MediaCommand::Play),
        1 => Some(MediaCommand::Pause),
        2 => Some(MediaCommand::Stop),
        6 => Some(MediaCommand::Next),
        7 => Some(MediaCommand::Previous),
        _ => None,
    }
}

pub struct MediaKeys {
    rx: Receiver<MediaCommand>,
    last_pushed: Option<MediaState>,
    #[cfg(windows)]
    inner: Option<win::Smtc>,
    #[cfg(target_os = "linux")]
    inner: Option<linux::MprisHandle>,
}

impl MediaKeys {
    /// `hwnd` is the main window handle on Windows (ignored elsewhere).
    /// Failure to initialise SMTC is non-fatal: media keys simply stay
    /// inactive and the reason is returned for the startup log.
    pub fn new(hwnd: Option<isize>) -> (Self, Option<String>) {
        let (tx, rx) = channel();
        #[cfg(windows)]
        {
            match hwnd {
                Some(hwnd) => match win::Smtc::new(hwnd, tx) {
                    Ok(smtc) => (
                        Self { rx, last_pushed: None, inner: Some(smtc) },
                        None,
                    ),
                    Err(e) => (
                        Self { rx, last_pushed: None, inner: None },
                        Some(format!("SMTC init failed: {e}")),
                    ),
                },
                None => (
                    Self { rx, last_pushed: None, inner: None },
                    Some("SMTC init skipped: no window handle".into()),
                ),
            }
        }
        #[cfg(target_os = "linux")]
        {
            let _ = hwnd;
            match linux::MprisHandle::new(tx) {
                Ok(handle) => (
                    Self { rx, last_pushed: None, inner: Some(handle) },
                    None,
                ),
                Err(e) => (
                    Self { rx, last_pushed: None, inner: None },
                    Some(format!("MPRIS init failed: {e}")),
                ),
            }
        }
        #[cfg(all(not(windows), not(target_os = "linux")))]
        {
            let _ = (hwnd, tx);
            (Self { rx, last_pushed: None }, None)
        }
    }

    /// Drain pending media-key commands (called from the UI poll loop).
    pub fn poll(&self) -> Vec<MediaCommand> {
        self.rx.try_iter().collect()
    }

    /// Push playback state to the OS when it changed since the last push.
    pub fn update(&mut self, state: MediaState) {
        if !state_changed(&self.last_pushed, &state) {
            return;
        }
        self.last_pushed = Some(state.clone());
        #[cfg(windows)]
        if let Some(smtc) = &self.inner {
            smtc.update(&state);
        }
        #[cfg(target_os = "linux")]
        if let Some(mpris) = &self.inner {
            mpris.update(&state);
        }
        #[cfg(all(not(windows), not(target_os = "linux")))]
        let _ = state;
    }
}

#[cfg(windows)]
mod win {
    use super::{command_for_button, MediaCommand, MediaState};
    use std::sync::mpsc::Sender;
    use windows::core::{factory, HSTRING, Interface};
    use windows::Foundation::Uri;
    use windows::Media::{
        MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls,
        SystemMediaTransportControlsButtonPressedEventArgs,
    };
    use windows::Storage::Streams::RandomAccessStreamReference;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::WinRT::{
        ISystemMediaTransportControlsInterop, RoInitialize, RO_INIT_SINGLETHREADED,
    };

    pub struct Smtc {
        controls: SystemMediaTransportControls,
    }

    impl Smtc {
        pub fn new(hwnd: isize, tx: Sender<MediaCommand>) -> Result<Self, String> {
            unsafe {
                // GPUI may already have initialised COM on this thread;
                // RPC_E_CHANGED_MODE / S_FALSE are both fine to ignore.
                let _ = RoInitialize(RO_INIT_SINGLETHREADED);
                let interop: ISystemMediaTransportControlsInterop =
                    factory::<SystemMediaTransportControls, _>()
                        .map_err(|e| e.to_string())?;
                let controls: SystemMediaTransportControls = interop
                    .GetForWindow(HWND(hwnd as *mut core::ffi::c_void))
                    .map_err(|e| e.to_string())?;
                controls.SetIsEnabled(true).map_err(|e| e.to_string())?;
                let _ = controls.SetIsPlayEnabled(true);
                let _ = controls.SetIsPauseEnabled(true);
                let _ = controls.SetIsStopEnabled(true);
                let _ = controls.SetIsNextEnabled(true);
                let _ = controls.SetIsPreviousEnabled(true);
                controls
                    .ButtonPressed(&windows::Foundation::TypedEventHandler::new(
                        move |_sender: windows::core::Ref<SystemMediaTransportControls>, args: windows::core::Ref<SystemMediaTransportControlsButtonPressedEventArgs>| {
                            if let Some(args) = args.as_ref() {
                                if let Ok(button) = args.Button() {
                                    if let Some(cmd) = command_for_button(button.0) {
                                        let _ = tx.send(cmd);
                                    }
                                }
                            }
                            Ok(())
                        },
                    ))
                    .map_err(|e| e.to_string())?;
                Ok(Self { controls })
            }
        }

        pub fn update(&self, state: &MediaState) {
            {
                let status = if !state.has_track {
                    MediaPlaybackStatus::Stopped
                } else if state.playing {
                    MediaPlaybackStatus::Playing
                } else {
                    MediaPlaybackStatus::Paused
                };
                let _ = self.controls.SetPlaybackStatus(status);
                if let Ok(updater) = self.controls.DisplayUpdater() {
                    if state.has_track {
                        let _ = updater.SetType(MediaPlaybackType::Music);
                        if let Ok(props) = updater.MusicProperties() {
                            let _ = props.SetTitle(&HSTRING::from(state.title.as_str()));
                            let _ = props.SetArtist(&HSTRING::from(state.artist.as_str()));
                            let _ = props.SetAlbumTitle(&HSTRING::from(state.album.as_str()));
                        }
                        if let Some(cover) = &state.cover {
                            // file:// URI for the cached cover image.
                            let uri_text = format!(
                                "file:///{}",
                                cover.to_string_lossy().replace('\\', "/")
                            );
                            if let Ok(uri) = Uri::CreateUri(&HSTRING::from(uri_text.as_str())) {
                                if let Ok(reference) =
                                    RandomAccessStreamReference::CreateFromUri(&uri)
                                {
                                    let _ = updater.SetThumbnail(&reference);
                                }
                            }
                        }
                    } else {
                        let _ = updater.ClearAll();
                    }
                    let _ = updater.Update();
                }
            }
        }
    }

    // Keep the Interface import used across windows-crate versions.
    #[allow(dead_code)]
    fn _assert_interface<T: Interface>() {}
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{command_for_button, MediaCommand, MediaState};
    use std::collections::HashMap;
    use std::sync::{mpsc::Sender, Arc, Mutex};
    use zbus::{interface, Array, ObjectPath, OwnedVariant, Variant};

    #[derive(Clone, Default)]
    pub(super) struct MprisState {
        generation: u64,
        has_track: bool,
        playing: bool,
        title: String,
        artist: String,
        album: String,
        cover: Option<std::path::PathBuf>,
    }

    impl MprisState {
        /// Apply a new snapshot; returns true when something changed.
        fn apply(&mut self, next: &MediaState) -> bool {
            let changed = self.has_track != next.has_track
                || self.playing != next.playing
                || self.title != next.title
                || self.artist != next.artist
                || self.album != next.album
                || self.cover != next.cover;
            if !changed {
                return false;
            }
            self.generation = self.generation.wrapping_add(1);
            self.has_track = next.has_track;
            self.playing = next.playing;
            self.title = next.title.clone();
            self.artist = next.artist.clone();
            self.album = next.album.clone();
            self.cover = next.cover.clone();
            true
        }
    }

    fn ov(v: Variant<'_>) -> OwnedVariant {
        v.try_to_owned().unwrap_or_else(|_| OwnedVariant::from(0u8))
    }

    /// Build the MPRIS `Metadata` dictionary (`a{sv}`) from our state.
    fn build_metadata(s: &MprisState) -> HashMap<String, OwnedVariant> {
        let mut m = HashMap::new();
        if !s.has_track {
            return m;
        }
        let track_id = format!("/org/mpris/MediaPlayer2/Track/{}", s.generation.max(1));
        if let Ok(path) = ObjectPath::try_from(track_id.as_str()) {
            m.insert("mpris:trackid".into(), ov(Variant::ObjectPath(path.into())));
        }
        m.insert("xesam:title".into(), ov(Variant::from(s.title.as_str())));
        m.insert("xesam:artist".into(), ov(Variant::Array(Array::from(vec![s.artist.as_str()]))));
        m.insert("xesam:album".into(), ov(Variant::from(s.album.as_str())));
        if let Some(cover) = &s.cover {
            let uri = format!("file://{}", cover.to_string_lossy());
            m.insert("mpris:artUrl".into(), ov(Variant::from(uri.as_str())));
        }
        m
    }

    fn playback_status(s: &MprisState) -> &'static str {
        if !s.has_track { "Stopped" } else if s.playing { "Playing" } else { "Paused" }
    }

    pub struct MprisHandle {
        state_tx: smol::channel::Sender<MediaState>,
        _thread: Option<std::thread::JoinHandle<()>>,
    }

    impl MprisHandle {
        pub fn new(tx: Sender<MediaCommand>) -> Result<Self, String> {
            let (state_tx, state_rx) = smol::channel::unbounded::<MediaState>();
            let server_state = Arc::new(Mutex::new(MprisState::default()));
            let thread = std::thread::Builder::new()
                .name("groove-mpris".into())
                .spawn(move || {
                    // One D-Bus connection, owned by this thread and its
                    // zruntime: it both serves the MPRIS interfaces and emits
                    // PropertiesChanged on the very same connection.
                    let result = zruntime::block_on(async move {
                        let conn = zbus::connection::Builder::session()
                            .name("org.mpris.MediaPlayer2.groove-rs")
                            .serve_at("/org/mpris/MediaPlayer2", MprisRoot)
                            .serve_at(
                                "/org/mpris/MediaPlayer2",
                                MprisPlayer::new(tx, server_state.clone()),
                            )
                            .build()
                            .await?;
                        while let Ok(next) = state_rx.recv().await {
                            let snapshot = {
                                let mut s = server_state
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                if !s.apply(&next) {
                                    continue;
                                }
                                s.clone()
                            };
                            let mut changed: HashMap<&str, OwnedVariant> = HashMap::new();
                            changed.insert("Metadata", ov(Variant::from(build_metadata(&snapshot))));
                            changed.insert(
                                "PlaybackStatus",
                                ov(Variant::from(playback_status(&snapshot))),
                            );
                            let body = (
                                "org.mpris.MediaPlayer2.Player",
                                changed,
                                Vec::<String>::new(),
                            );
                            conn.emit_signal(
                                None::<&str>,
                                "/org/mpris/MediaPlayer2",
                                "org.freedesktop.DBus.Properties",
                                "PropertiesChanged",
                                &body,
                            )
                            .await?;
                        }
                        Ok::<(), zbus::Error>(())
                    });
                    if let Err(e) = result {
                        crate::log_startup(&format!("MPRIS server stopped: {e}"));
                    }
                })
                .map_err(|e| e.to_string())?;

            Ok(Self { state_tx, _thread: Some(thread) })
        }

        pub fn update(&self, next: &MediaState) {
            let _ = self.state_tx.try_send(next.clone());
        }
    }

    struct MprisRoot;

    #[interface(name = "org.mpris.MediaPlayer2")]
    impl MprisRoot {
        fn raise(&self) {}
        fn quit(&self) {}
        #[zbus(property)]
        fn can_quit(&self) -> bool { false }
        #[zbus(property)]
        fn can_raise(&self) -> bool { false }
        #[zbus(property)]
        fn has_track_list(&self) -> bool { false }
        #[zbus(property)]
        fn identity(&self) -> &str { "Groove 音乐" }
        #[zbus(property)]
        fn desktop_entry(&self) -> &str { "groove-rs" }
        #[zbus(property)]
        fn supported_uri_schemes(&self) -> Vec<String> { vec!["file".into()] }
        #[zbus(property)]
        fn supported_mime_types(&self) -> Vec<String> {
            vec!["audio/mpeg".into(), "audio/flac".into(), "audio/x-wav".into(), "audio/ogg".into()]
        }
    }

    struct MprisPlayer {
        tx: Sender<MediaCommand>,
        state: Arc<Mutex<MprisState>>,
    }

    impl MprisPlayer {
        fn new(tx: Sender<MediaCommand>, state: Arc<Mutex<MprisState>>) -> Self {
            Self { tx, state }
        }
        fn send(&self, code: i32) {
            if let Some(cmd) = command_for_button(code) {
                let _ = self.tx.send(cmd);
            }
        }
        fn snapshot(&self) -> MprisState {
            self.state.lock().map(|s| s.clone()).unwrap_or_default()
        }
    }

    #[interface(name = "org.mpris.MediaPlayer2.Player")]
    impl MprisPlayer {
        fn play(&self) { self.send(0); }
        fn pause(&self) { self.send(1); }
        fn stop(&self) { self.send(2); }
        fn next(&self) { self.send(6); }
        fn previous(&self) { self.send(7); }
        fn play_pause(&self) { let _ = self.tx.send(MediaCommand::Toggle); }

        #[zbus(property)]
        fn playback_status(&self) -> &'static str { playback_status(&self.snapshot()) }
        #[zbus(property)]
        fn metadata(&self) -> HashMap<String, OwnedVariant> { build_metadata(&self.snapshot()) }
        #[zbus(property)]
        fn rate(&self) -> f64 { 1.0 }
        #[zbus(property)]
        fn minimum_rate(&self) -> f64 { 1.0 }
        #[zbus(property)]
        fn maximum_rate(&self) -> f64 { 1.0 }
        #[zbus(property)]
        fn shuffle(&self) -> bool { false }
        #[zbus(property)]
        fn loop_status(&self) -> &'static str { "Playlist" }
        #[zbus(property)]
        fn can_go_next(&self) -> bool { true }
        #[zbus(property)]
        fn can_go_previous(&self) -> bool { true }
        #[zbus(property)]
        fn can_play(&self) -> bool { true }
        #[zbus(property)]
        fn can_pause(&self) -> bool { true }
        #[zbus(property)]
        fn can_seek(&self) -> bool { true }
        #[zbus(property)]
        fn can_control(&self) -> bool { true }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn mpris_metadata_reflects_state() {
            let mut s = MprisState::default();
            assert!(build_metadata(&s).is_empty());
            assert_eq!(playback_status(&s), "Stopped");
            s.has_track = true;
            s.playing = true;
            s.title = "夜曲".into();
            s.artist = "歌手".into();
            s.album = "专辑".into();
            let m = build_metadata(&s);
            assert_eq!(playback_status(&s), "Playing");
            assert_eq!(
                m.get("xesam:title")
                    .and_then(|v| v.downcast_ref::<String>().ok())
                    .as_deref(),
                Some("夜曲")
            );
            assert!(m.contains_key("mpris:trackid"));
            assert!(m.contains_key("xesam:artist"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_codes_map_to_commands() {
        assert_eq!(command_for_button(0), Some(MediaCommand::Play));
        assert_eq!(command_for_button(1), Some(MediaCommand::Pause));
        assert_eq!(command_for_button(2), Some(MediaCommand::Stop));
        assert_eq!(command_for_button(6), Some(MediaCommand::Next));
        assert_eq!(command_for_button(7), Some(MediaCommand::Previous));
        // Record / FastForward / Rewind / channel buttons: not handled.
        assert_eq!(command_for_button(3), None);
        assert_eq!(command_for_button(4), None);
        assert_eq!(command_for_button(5), None);
        assert_eq!(command_for_button(99), None);
    }

    #[test]
    fn state_push_is_deduped() {
        let a = MediaState {
            has_track: true,
            playing: true,
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            cover: None,
        };
        assert!(state_changed(&None, &a));
        assert!(!state_changed(&Some(a.clone()), &a));
        let mut paused = a.clone();
        paused.playing = false;
        assert!(state_changed(&Some(a), &paused));
    }
}
