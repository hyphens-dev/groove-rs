use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// A single playable track in the library.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Track {
    pub id: usize,
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    /// Album artist (falls back to track artist); albums group by this so
    /// compilations with per-track artists stay one album.
    pub album_artist: String,
    pub album: String,
    pub duration: Duration,
    pub track_number: u32,
    pub year: Option<u32>,
    pub genre: String,
    /// Where display metadata came from ("文件标签" or "插件 <id>").
    pub metadata_source: String,
    /// Cached cover image on disk (decoded from tags or generated).
    pub cover: Option<PathBuf>,
    /// Pre-blurred cover used by the Now Playing background.
    pub cover_blur: Option<PathBuf>,
    /// Time-synced lyrics (embedded tag, sibling .lrc, or generated demo).
    pub lyrics: Vec<LyricLine>,
    /// Where the lyrics came from (for the debug info panel).
    pub lyrics_source: String,
    /// Container/codec label from the file extension, e.g. "FLAC".
    pub format: String,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u8>,
    pub bitrate_kbps: Option<u32>,
    pub channels: Option<u8>,
    /// Precomputed lowercase search haystack (title/artist/album). Built once
    /// at scan time so search does not allocate per track per render.
    pub search_text: String,
}

impl Track {
    pub fn display_title(&self) -> &str {
        // Scan fills an empty tag title from the file stem (lossy), so this
        // fallback only fires for a stemless path.
        if self.title.trim().is_empty() {
            "Unknown title"
        } else {
            &self.title
        }
    }

    pub fn display_artist(&self) -> &str {
        if self.artist.trim().is_empty() {
            "Unknown artist"
        } else {
            &self.artist
        }
    }

    pub fn display_album(&self) -> &str {
        if self.album.trim().is_empty() {
            "Unknown album"
        } else {
            &self.album
        }
    }

    pub fn duration_text(&self) -> String {
        format_duration(self.duration)
    }

    /// Index of the lyric line active at the given position.
    /// `None` before the first line starts (nothing to highlight yet).
    pub fn lyric_index_at(&self, pos: Duration) -> Option<usize> {
        let idx = self.lyrics.partition_point(|line| line.time <= pos);
        idx.checked_sub(1)
    }

    /// Small quality badge text, e.g. "Hi-Res" or "FLAC". `None` for
    /// ordinary lossy files so lists stay clean.
    pub fn quality_badge(&self) -> Option<String> {
        let hi_res = self.sample_rate.map(|r| r > 48_000).unwrap_or(false)
            || self.bit_depth.map(|b| b > 16).unwrap_or(false);
        if hi_res {
            Some("Hi-Res".into())
        } else if matches!(self.format.as_str(), "FLAC" | "WAV" | "ALAC" | "APE" | "AIFF") {
            Some(self.format.clone())
        } else {
            None
        }
    }

    /// One-line technical summary for debug info / tooltips.
    pub fn quality_text(&self) -> String {
        let mut parts = vec![self.format.clone()];
        if let (Some(bits), Some(rate)) = (self.bit_depth, self.sample_rate) {
            parts.push(format!("{}bit/{:.1}kHz", bits, rate as f32 / 1000.0));
        } else if let Some(rate) = self.sample_rate {
            parts.push(format!("{:.1}kHz", rate as f32 / 1000.0));
        }
        if let Some(kbps) = self.bitrate_kbps {
            parts.push(format!("{}kbps", kbps));
        }
        if let Some(ch) = self.channels {
            parts.push(format!("{}ch", ch));
        }
        parts.join(" · ")
    }
}

/// One timestamped lyric line.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LyricLine {
    pub time: Duration,
    pub text: String,
}

/// An album grouped from tracks.
#[derive(Clone, Debug)]
pub struct Album {
    pub id: usize,
    pub title: String,
    pub artist: String,
    pub year: Option<u32>,
    pub cover: Option<PathBuf>,
    pub track_ids: Vec<usize>,
}

pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{}:{:02}:{:02}", h, m, s)
    } else {
        format!("{}:{:02}", m, s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavItem {
    Home,
    MyMusic,
    Radio,
    Browse,
    Playlists,
    Settings,
}

impl NavItem {
    pub fn label(self) -> &'static str {
        match self {
            NavItem::Home => "首页",
            NavItem::MyMusic => "我的音乐",
            NavItem::Radio => "电台",
            NavItem::Browse => "浏览",
            NavItem::Playlists => "播放列表",
            NavItem::Settings => "设置",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

/// The mini-player looks from the Groove concept art (four in total).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MiniStyle {
    /// Landscape: cover thumbnail at top-left, title left-aligned beside it.
    CoverCard,
    /// Landscape: no cover; title centered at the top for a minimal look.
    Minimal,
    /// Square: large cover on top with progress, title and controls below.
    SquareCover,
    /// Square: full-bleed blurred cover with floating controls in the middle.
    Floating,
}

impl MiniStyle {
    pub fn label(self) -> &'static str {
        match self {
            MiniStyle::CoverCard => "封面卡片",
            MiniStyle::Minimal => "极简居中",
            MiniStyle::SquareCover => "方形封面",
            MiniStyle::Floating => "悬浮控件",
        }
    }

    /// Window size (width, height) for this mini style.
    pub fn window_size(self) -> (f32, f32) {
        match self {
            MiniStyle::CoverCard | MiniStyle::Minimal => (420., 148.),
            MiniStyle::SquareCover => (340., 500.),
            MiniStyle::Floating => (340., 340.),
        }
    }

    pub fn all() -> [MiniStyle; 4] {
        [Self::CoverCard, Self::Minimal, Self::SquareCover, Self::Floating]
    }
}

/// How the Now Playing page arranges cover art vs. the lyrics panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NowPlayingLayout {
    /// Large cover on top, centered — the classic Groove "now playing" look.
    Centered,
    /// Cover on the left, time-synced lyrics on the right.
    Lyrics,
}

impl NowPlayingLayout {
    pub fn label(self) -> &'static str {
        match self {
            NowPlayingLayout::Centered => "经典居中",
            NowPlayingLayout::Lyrics => "封面在左 · 歌词在右",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequential_candidates_wrap_once() {
        assert_eq!(sequential_candidates(2, 4), vec![3, 0, 1, 2]);
        assert_eq!(sequential_candidates(0, 1), vec![0]);
        assert!(sequential_candidates(0, 0).is_empty());
    }

    #[test]
    fn shuffled_positions_exclude_current_without_repeats() {
        let v = shuffled_positions(10, Some(3));
        assert_eq!(v.len(), 9);
        assert!(!v.contains(&3));
        let mut sorted = v.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 9);
    }

    #[test]
    fn duration_formats_hours() {
        assert_eq!(format_duration(Duration::from_secs(65)), "1:05");
        assert_eq!(format_duration(Duration::from_secs(3725)), "1:02:05");
    }
}

/// Small xorshift64* PRNG for shuffle (no external rand dependency).
pub fn rand_u64() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static S: AtomicU64 = AtomicU64::new(0);
    let mut x = S.load(Ordering::Relaxed);
    if x == 0 {
        x = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e3779b97f4a7c15)
            | 1;
    }
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    S.store(x, Ordering::Relaxed);
    x.wrapping_mul(0x2545f4914f6cdd1d)
}

/// Queue positions after `pos`, wrapping to the start, each exactly once.
pub fn sequential_candidates(pos: usize, len: usize) -> Vec<usize> {
    if len == 0 {
        return Vec::new();
    }
    (1..=len).map(|step| (pos + step) % len).collect()
}

/// All queue positions in random order, optionally excluding `exclude`
/// (the current track, so shuffle-next never repeats it immediately and
/// failed tracks are not retried within one advance).
pub fn shuffled_positions(len: usize, exclude: Option<usize>) -> Vec<usize> {
    let mut v: Vec<usize> = (0..len).filter(|i| Some(*i) != exclude).collect();
    for i in (1..v.len()).rev() {
        let j = (rand_u64() as usize) % (i + 1);
        v.swap(i, j);
    }
    v
}
