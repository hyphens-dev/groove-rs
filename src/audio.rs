use anyhow::Result;
use rodio::{Decoder, DeviceSinkBuilder, Player};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::time::Duration;

use crate::eq::{EqController, EqSnapshot, EqSource};

/// Thin wrapper around rodio. Kept separate from the UI so the player can be
/// swapped without touching any view code.
pub struct AudioEngine {
    _handle: rodio::MixerDeviceSink,
    player: Player,
    /// Shared EQ parameters. The UI pushes updates here while audio plays.
    eq: EqController,
}

impl AudioEngine {
    pub fn new(eq: EqController) -> Result<Self> {
        let handle = DeviceSinkBuilder::open_default_sink()?;
        let player = Player::connect_new(&handle.mixer());
        Ok(Self { _handle: handle, player, eq })
    }

    /// Access the shared EQ controller so the UI can push live parameter changes.
    pub fn eq(&self) -> &EqController { &self.eq }

    /// Apply a new EQ snapshot without restarting playback.
    pub fn set_eq(&self, snapshot: EqSnapshot) { self.eq.set(snapshot); }

    pub fn play(&self, path: &Path) -> Result<()> {
        let file = File::open(path)?;
        let decoder = Decoder::new(BufReader::with_capacity(64 * 1024, file))?;
        // Wrap the decoder in the live EQ filter chain. The controller is shared,
        // so slider changes take effect on the very next audio callback.
        let source = EqSource::new(decoder, self.eq.clone());
        self.player.clear();
        self.player.append(source);
        self.player.play();
        Ok(())
    }

    pub fn pause(&self) { self.player.pause(); }
    pub fn resume(&self) { self.player.play(); }
    pub fn is_paused(&self) -> bool { self.player.is_paused() }
    pub fn set_volume(&self, volume: f32) {
        let v = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 0.7 };
        self.player.set_volume(v);
    }
    pub fn volume(&self) -> f32 { self.player.volume() }
    pub fn position(&self) -> Duration { self.player.get_pos() }
    /// Seek; returns false when the decoder cannot seek (some streams),
    /// so the UI does not pretend the position moved.
    pub fn seek(&self, pos: Duration) -> bool { self.player.try_seek(pos).is_ok() }
    pub fn finished(&self) -> bool { self.player.empty() }
    /// Stop and drop the current source (used when playback fails to start).
    pub fn stop(&self) { self.player.clear(); }
}
