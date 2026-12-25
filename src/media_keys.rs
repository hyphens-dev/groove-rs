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
//! Other platforms: a no-op stub with the same API, so call sites stay
//! platform-agnostic. (Linux MPRIS is a possible follow-up.)

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaCommand {
    Play,
    Pause,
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
        #[cfg(not(windows))]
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
        #[cfg(not(windows))]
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
