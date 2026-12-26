//! CI screenshot mode: `--screenshots <dir>` renders the main pages with a
//! built-in demo library and writes PNGs via GPUI's offscreen
//! `Window::render_to_image` (DirectX staging-texture readback on Windows),
//! so it works on a display-less CI runner. Every page is best-effort: a
//! failure is logged and the sequence moves on; the app always exits.

use crate::library::Library;
use crate::model::{Album, LyricLine, Track};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Pages captured, in order: (file stem, human label).
pub const PAGES: &[(&str, &str)] = &[
    ("main", "主视图"),
    ("now-playing", "正在播放"),
    ("lyrics", "歌词"),
    ("album", "专辑详情"),
    ("queue", "播放队列"),
    ("equalizer", "均衡器"),
    ("settings", "设置"),
    ("mini", "迷你播放器"),
];

/// Parse `--screenshots <dir>` (also `--screenshot <dir>`) from argv.
/// Returns the output directory; other args are left for music dirs.
pub fn parse_args<I: Iterator<Item = String>>(args: I) -> Option<PathBuf> {
    let mut it = args.peekable();
    while let Some(arg) = it.next() {
        if arg == "--screenshots" || arg == "--screenshot" {
            return it.next().map(PathBuf::from);
        }
        if let Some(rest) = arg.strip_prefix("--screenshots=") {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

/// Overall watchdog budget for the whole sequence.
pub fn total_timeout() -> Duration {
    Duration::from_secs(90)
}

/// Generate a gradient cover PNG (no external assets needed).
fn write_cover(path: &Path, top: [u8; 3], bottom: [u8; 3]) {
    let (w, h) = (480u32, 480u32);
    let mut img = image::RgbImage::new(w, h);
    for y in 0..h {
        let t = y as f32 / h as f32;
        let c = [
            (top[0] as f32 + (bottom[0] as f32 - top[0] as f32) * t) as u8,
            (top[1] as f32 + (bottom[1] as f32 - top[1] as f32) * t) as u8,
            (top[2] as f32 + (bottom[2] as f32 - top[2] as f32) * t) as u8,
        ];
        for x in 0..w {
            // Soft diagonal sheen so covers do not look like flat blocks.
            let sheen = ((x as f32 + y as f32) / (w + h) as f32 * 40.0) as u8;
            img.put_pixel(x, y, image::Rgb([
                c[0].saturating_add(sheen),
                c[1].saturating_add(sheen),
                c[2].saturating_add(sheen),
            ]));
        }
    }
    let _ = img.save(path);
}

/// Built-in demo library: 4 albums x 3 tracks, generated covers, synced
/// lyrics. Paths are fictional; nothing is read from disk except the
/// generated cover PNGs in the temp dir.
pub fn demo_library() -> Library {
    let cover_dir = std::env::temp_dir().join("groove-rs-screenshot-covers");
    let _ = std::fs::create_dir_all(&cover_dir);
    let albums_data: [(&str, &str, u32, [u8; 3], [u8; 3], [&str; 3]); 4] = [
        ("午夜电台", "林晚舟", 2024, [38, 52, 120], [120, 40, 90],
         ["城市灯火", "末班地铁", "雨停之后"]),
        ("山海之间", "陈默", 2023, [20, 90, 80], [30, 60, 140],
         ["出发", "云层之上", "归途"]),
        ("夏日汽水", "苏打乐队", 2025, [230, 140, 40], [200, 60, 80],
         ["冰镇夏天", "海边公路", "晚风"]),
        ("静默飞行", "Nocturne", 2022, [60, 60, 90], [20, 20, 40],
         ["起飞", "平流层", "降落"]),
    ];
    let lyric_texts = [
        "城市的灯火一盏盏亮起", "我们走在回家的路上", "风把故事吹得很远",
        "时间在指尖轻轻流淌", "这一刻只想停留", "明天会是晴天吗",
    ];
    let mut tracks = Vec::new();
    let mut albums = Vec::new();
    for (ai, (album, artist, year, top, bottom, titles)) in albums_data.iter().enumerate() {
        let cover = cover_dir.join(format!("cover-{ai}.png"));
        write_cover(&cover, *top, *bottom);
        let mut track_ids = Vec::new();
        for (ti, title) in titles.iter().enumerate() {
            let id = tracks.len();
            track_ids.push(id);
            let lyrics = lyric_texts.iter().enumerate().map(|(i, text)| LyricLine {
                time: Duration::from_secs(i as u64 * 18),
                text: text.to_string(),
            }).collect();
            tracks.push(Track {
                id,
                path: PathBuf::from(format!("/demo/{album}/{title}.flac")),
                title: title.to_string(),
                artist: artist.to_string(),
                album_artist: artist.to_string(),
                album: album.to_string(),
                duration: Duration::from_secs(214 + (ai * 17 + ti * 23) as u64),
                track_number: (ti + 1) as u32,
                year: Some(*year),
                genre: "流行".into(),
                metadata_source: "演示数据".into(),
                cover: Some(cover.clone()),
                cover_blur: Some(cover.clone()),
                lyrics,
                lyrics_source: "演示数据".into(),
                format: "FLAC".into(),
                sample_rate: Some(96_000),
                bit_depth: Some(24),
                bitrate_kbps: Some(2_304),
                channels: Some(2),
                search_text: format!("{} {} {}", title, artist, album).to_lowercase(),
            });
        }
        albums.push(Album {
            id: ai,
            title: album.to_string(),
            artist: artist.to_string(),
            year: Some(*year),
            cover: Some(cover),
            track_ids,
        });
    }
    Library { tracks, albums }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_screenshots_arg() {
        let args = vec!["--screenshots".to_string(), "shots".to_string()];
        assert_eq!(parse_args(args.into_iter()), Some(PathBuf::from("shots")));
        let args = vec!["--screenshots=out".to_string()];
        assert_eq!(parse_args(args.into_iter()), Some(PathBuf::from("out")));
        let args = vec!["/music".to_string()];
        assert_eq!(parse_args(args.into_iter()), None);
    }

    #[test]
    fn demo_library_shape() {
        let lib = demo_library();
        assert_eq!(lib.albums.len(), 4);
        assert_eq!(lib.tracks.len(), 12);
        assert!(lib.tracks.iter().all(|t| !t.lyrics.is_empty()));
        assert!(lib.tracks.iter().all(|t| t.cover.as_ref().map(|p| p.exists()).unwrap_or(false)));
    }
}
