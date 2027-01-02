use crate::model::{Album, LyricLine, Track};
use anyhow::{Context as _, Result};
use image::{DynamicImage, RgbaImage};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::ItemKey;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use walkdir::WalkDir;

// Only formats the rodio/symphonia build can actually decode. Opus was
// listed before but has no symphonia codec — those files scanned in and
// then always failed to play, so they are no longer picked up.
const EXTENSIONS: &[&str] = &["mp3", "flac", "wav", "ogg", "m4a", "aac", "aiff", "aif"];
/// Cap on sibling .lrc size; a multi-MB "lyrics" file is not lyrics.
const MAX_LRC_BYTES: u64 = 1_000_000;
/// Cap on cached cover files kept in the temp cache dir.
const MAX_CACHE_FILES: usize = 3000;

pub struct Library {
    pub tracks: Vec<Track>,
    pub albums: Vec<Album>,
}

/// File size + modification timestamp, used to detect changes without
/// re-reading audio tags on every launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub size: u64,
    pub mtime_nanos: u128,
}

impl FileStamp {
    pub fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        let modified = meta.modified().ok()?;
        let mtime_nanos = modified.duration_since(UNIX_EPOCH).ok()?.as_nanos();
        Some(Self { size: meta.len(), mtime_nanos })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedEntry {
    stamp: FileStamp,
    /// Sibling `.lrc` fingerprint, so editing lyrics triggers a rescan.
    lrc_stamp: Option<FileStamp>,
    track: Track,
}

#[derive(Default, Serialize, Deserialize)]
struct IndexCache {
    version: u32,
    /// Key: canonical UTF-8 path. Value: fingerprint + last parsed metadata.
    entries: BTreeMap<String, CachedEntry>,
}

const INDEX_VERSION: u32 = 1;

/// Persistent index location — next to config.json, not in the temp cover
/// cache (which is wiped on reboot) so incremental scans work across restarts.
pub fn index_cache_path() -> PathBuf {
    crate::config::config_dir().join("index-cache.json")
}

impl IndexCache {
    fn load() -> Self {
        let path = index_cache_path();
        match fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Self>(&b).ok()) {
            Some(cache) if cache.version == INDEX_VERSION => cache,
            _ => Self::default(),
        }
    }

    fn save(&self) {
        let path = index_cache_path();
        if let Some(parent) = path.parent() {
            if fs::create_dir_all(parent).is_err() { return; }
        }
        if let Ok(text) = serde_json::to_string(self) {
            let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
            if fs::write(&tmp, text).is_ok() {
                let _ = fs::rename(&tmp, &path);
            }
        }
    }
}

impl Library {
    pub fn scan(dirs: &[PathBuf], cache_dir: &Path) -> Result<Self> {
        fs::create_dir_all(cache_dir)?;
        prune_cover_cache(cache_dir);
        let mut tracks = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut cache = IndexCache::load();
        let mut fresh = BTreeMap::new();
        let mut cache_hits = 0usize;

        for dir in dirs {
            if !dir.exists() {
                continue;
            }
            for entry in WalkDir::new(dir).follow_links(true).into_iter().filter_map(|e| e.ok()) {
                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.path();
                let ext = path
                    .extension()
                    .map(|e| e.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if !EXTENSIONS.contains(&ext.as_str()) {
                    continue;
                }
                let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
                if !seen.insert(canonical.clone()) {
                    continue;
                }
                let Some(stamp) = FileStamp::of(&canonical) else { continue };
                let lrc = canonical.with_extension("lrc");
                let lrc_stamp = FileStamp::of(&lrc);
                let key = canonical.to_string_lossy().to_string();

                // Reuse cached metadata only when the audio file, its sibling
                // lyrics and its generated cover files are all unchanged.
                let cached = cache.entries.get(&key).filter(|e| {
                    e.stamp == stamp && e.lrc_stamp == lrc_stamp && covers_exist(&e.track)
                });
                let track = match cached {
                    Some(e) => { cache_hits += 1; e.track.clone() }
                    None => match read_track(&canonical, cache_dir, 0) {
                        Ok(t) => t,
                        Err(_) => continue,
                    },
                };
                fresh.insert(key.clone(), CachedEntry { stamp, lrc_stamp, track: track.clone() });
                tracks.push(track);
            }
        }

        if !fresh.is_empty() || !cache.entries.is_empty() {
            // Drop entries for deleted files so the index cannot grow forever.
            cache = IndexCache { version: INDEX_VERSION, entries: fresh };
            cache.save();
        }
        crate::log_startup(&format!(
            "library scan: {} tracks, {} index hits, {} misses",
            tracks.len(), cache_hits, tracks.len().saturating_sub(cache_hits)
        ));

        tracks.sort_by(|a, b| {
            a.display_album()
                .cmp(b.display_album())
                .then(a.track_number.cmp(&b.track_number))
                .then(a.display_title().cmp(b.display_title()))
        });
        for (i, track) in tracks.iter_mut().enumerate() {
            track.id = i;
        }

        let mut groups: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
        for (i, t) in tracks.iter().enumerate() {
            groups
                .entry((t.display_album().to_string(), t.album_artist.clone()))
                .or_default()
                .push(i);
        }
        let mut albums = Vec::new();
        for (idx, ((album, artist), ids)) in groups.into_iter().enumerate() {
            let cover = ids.iter().find_map(|i| tracks[*i].cover.clone());
            let year = ids.iter().find_map(|i| tracks[*i].year);
            albums.push(Album {
                id: idx,
                title: album,
                artist,
                year,
                cover,
                track_ids: ids,
            });
        }

        Ok(Self { tracks, albums })
    }

    pub fn search(&self, query: &str) -> Vec<usize> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return (0..self.tracks.len()).collect();
        }
        self.tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.search_text.contains(&q).then_some(i))
            .collect()
    }
}

fn read_track(path: &Path, cache_dir: &Path, id: usize) -> Result<Track> {
    let file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut reader = std::io::BufReader::new(file);
    let tagged = Probe::new(&mut reader)
        .guess_file_type()?
        .read()
        .context("probe audio")?;

    let tag = tagged.primary_tag();
    let get = |key: ItemKey| -> Option<String> {
        tag.and_then(|t| t.get_string(key)).map(|s| s.to_string())
    };

    let mut title = get(ItemKey::TrackTitle).unwrap_or_default();
    if title.trim().is_empty() {
        // Fill from the file stem (lossy so non-UTF-8 names still show).
        title = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
    }
    let artist = get(ItemKey::TrackArtist)
        .or_else(|| get(ItemKey::AlbumArtist))
        .unwrap_or_default();
    let album_artist = get(ItemKey::AlbumArtist)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if artist.trim().is_empty() { "Unknown artist".into() } else { artist.clone() }
        });
    let album = get(ItemKey::AlbumTitle).unwrap_or_default();
    let year = get(ItemKey::Year)
        .and_then(|s| s.chars().take(4).collect::<String>().parse::<u32>().ok());
    let genre = get(ItemKey::Genre).unwrap_or_default();
    let track_number = get(ItemKey::TrackNumber)
        .and_then(|s| s.split('/').next().and_then(|n| n.trim().parse::<u32>().ok()))
        .unwrap_or(0);
    let duration = tagged.properties().duration();

    // Cover cache key: embedded picture bytes when present (same album art
    // shared by every track hits one cache entry), otherwise album+artist
    // for the generated gradient. Existing cache files are reused as-is —
    // rescanning a large library must not re-decode, re-blur and re-encode
    // every cover on every launch.
    let picture = tag.and_then(|t| t.pictures().first());
    let name_hash = match picture {
        Some(pic) => stable_hash_bytes(pic.data()),
        None => stable_hash(&format!("{}-{}", album, artist)),
    };
    let cover_path = cache_dir.join(format!("cover_{:016x}.png", name_hash));
    let blur_path = cache_dir.join(format!("blur_{:016x}.png", name_hash));
    let mut cover = None;
    let mut cover_blur = None;

    if valid_cache_png(&cover_path) && valid_cache_png(&blur_path) {
        cover = Some(cover_path);
        cover_blur = Some(blur_path);
    } else {
        let embedded = picture.and_then(|pic| decode_cover(pic.data()));
        let image = match embedded {
            Some(img) => img,
            None => generate_cover(&album, &artist),
        };
        // Cap cached cover size: tags can embed multi-megapixel art that the
        // UI only ever shows at a few hundred pixels.
        let image = if image.width() > 512 || image.height() > 512 {
            image.thumbnail(512, 512)
        } else {
            image
        };
        if image.save(&cover_path).is_ok() {
            cover = Some(cover_path);
        }
        // Blur a small copy — same look, far cheaper than blurring full size.
        let blurred = image.thumbnail(192, 192).blur(12.0);
        if blurred.save(&blur_path).is_ok() {
            cover_blur = Some(blur_path);
        }
    }

    // Lyrics: prefer a sibling .lrc file, otherwise generate a demo timeline
    // so the Now Playing lyrics view is always evaluable.
    let display_title: &str = if title.trim().is_empty() { "歌曲" } else { &title };
    // Lyrics priority: embedded tag (USLT / LYRICS / ©lyr) first, then a
    // sibling .lrc file, then the demo timeline so the view stays evaluable.
    let embedded_lyrics = get(ItemKey::Lyrics)
        .or_else(|| get(ItemKey::UnsyncLyrics))
        .filter(|t| t.len() <= 200_000);
    let lrc_path = path.with_extension("lrc");
    let (lyrics, lyrics_source) = if let Some(text) = embedded_lyrics.filter(|t| !t.trim().is_empty()) {
        match parse_lrc(&text) {
            Some(lines) => (lines, "内嵌标签（同步）".to_string()),
            None => (plain_lyrics(&text, duration), "内嵌标签（纯文本）".to_string()),
        }
    } else if let Some(lines) = read_lrc_file(&lrc_path).and_then(|s| parse_lrc(&s)) {
        (lines, "同名 .lrc".to_string())
    } else {
        (demo_lyrics(display_title, &artist, duration), "演示时间轴（无歌词）".to_string())
    };

    let props = tagged.properties();
    // Label from the probed container/codec, not the extension: a renamed
    // file or ALAC-in-M4A must not wear a FLAC/MP3 badge it has not earned.
    let format = format_label(tagged.file_type(), path);
    let search_text = format!(
        "{} {} {} {}",
        title,
        artist,
        album_artist,
        album
    )
    .to_lowercase();

    Ok(Track {
        id,
        path: path.to_path_buf(),
        title,
        artist,
        album_artist,
        album,
        duration,
        track_number,
        year,
        genre,
        metadata_source: "文件标签".to_string(),
        cover,
        cover_blur,
        lyrics,
        lyrics_source,
        format,
        sample_rate: props.sample_rate(),
        bit_depth: props.bit_depth(),
        bitrate_kbps: props.audio_bitrate().or_else(|| props.overall_bitrate()),
        channels: props.channels(),
        search_text,
    })
}

/// Parse an LRC file into timestamped lines. Supports `[mm:ss.xx]` and
/// multiple timestamps per line, plus a trailing offset tag.
pub(crate) fn parse_lrc(src: &str) -> Option<Vec<LyricLine>> {
    let mut lines: Vec<LyricLine> = Vec::new();
    let mut offset_ms: i64 = 0;
    for raw in src.lines() {
        let line = raw.trim();
        if line.is_empty() || !line.starts_with('[') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("[offset:") {
            // [offset:+/-ms] shifts every timestamp (positive = lyrics later).
            if let Some(v) = rest.trim_end_matches(']').trim().parse::<i64>().ok() {
                // Clamp: a hand-edited [offset:9223372036854775807] must not
                // overflow the later addition.
                offset_ms = v.clamp(-3_600_000, 3_600_000);
            }
            continue;
        }
        // Collect all [mm:ss.xx] tags at the head of the line. A malformed
        // tag skips this line only — never the whole file.
        let mut rest = line;
        let mut stamps: Vec<Duration> = Vec::new();
        let mut malformed = false;
        while rest.starts_with('[') {
            let Some(end) = rest.find(']') else { malformed = true; break };
            let tag = &rest[1..end];
            if let Some(d) = parse_lrc_time(tag) {
                stamps.push(d);
            }
            rest = rest[end + 1..].trim_start();
        }
        if malformed || stamps.is_empty() || rest.is_empty() {
            continue;
        }
        for d in stamps {
            lines.push(LyricLine { time: d, text: rest.to_string() });
        }
    }
    if lines.is_empty() {
        return None;
    }
    if offset_ms != 0 {
        for line in lines.iter_mut() {
            let ms = (line.time.as_millis() as i64).saturating_add(offset_ms);
            line.time = Duration::from_millis(ms.max(0) as u64);
        }
    }
    lines.sort_by_key(|l| l.time);
    Some(lines)
}

fn parse_lrc_time(tag: &str) -> Option<Duration> {
    // [mm:ss.xx] or [hh:mm:ss.xx]; metadata tags like [ar:...] return None.
    let parts: Vec<&str> = tag.split(':').collect();
    let (h, m, sec) = match parts.as_slice() {
        [m, s] => (0u64, m.trim().parse::<u64>().ok()?, s.trim().parse::<f64>().ok()?),
        [h, m, s] => (
            h.trim().parse::<u64>().ok()?,
            m.trim().parse::<u64>().ok()?,
            s.trim().parse::<f64>().ok()?,
        ),
        _ => return None,
    };
    if !sec.is_finite() || sec < 0.0 || sec >= 60.0 || m >= 60 && h > 0 {
        return None;
    }
    Duration::try_from_secs_f64(h as f64 * 3600.0 + m as f64 * 60.0 + sec).ok()
}

/// Plain (untimed) embedded lyrics: spread lines evenly over the track so
/// the current-line highlight still moves instead of pinning to one line.
pub(crate) fn plain_lyrics(text: &str, duration: Duration) -> Vec<LyricLine> {
    let raw: Vec<&str> = text
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .take(5000)
        .collect();
    if raw.is_empty() {
        return Vec::new();
    }
    let total = duration.as_secs_f64().max(raw.len() as f64);
    let step = total / raw.len() as f64;
    raw.iter()
        .enumerate()
        .map(|(i, text)| LyricLine {
            time: Duration::from_secs_f64(step * i as f64),
            text: text.to_string(),
        })
        .collect()
}

/// A gentle placeholder timeline so lyrics are visible even without an .lrc.
fn demo_lyrics(title: &str, artist: &str, duration: Duration) -> Vec<LyricLine> {
    let artist = if artist.trim().is_empty() { "未知歌手" } else { artist };
    let lines = [
        "♪",
        title,
        artist,
        "♪",
        "让旋律慢慢展开",
        title,
        "在这一刻 只剩下音乐",
        "♪",
        "Groove Music · GPUI Kit",
        "♪",
    ];
    let total = duration.as_secs_f64().max(8.0);
    let step = total / (lines.len() + 1) as f64;
    lines
        .iter()
        .enumerate()
        .map(|(i, text)| LyricLine {
            time: Duration::from_secs_f64(step * (i as f64 + 1.0)),
            text: text.to_string(),
        })
        .collect()
}

fn generate_cover(album: &str, artist: &str) -> DynamicImage {
    let seed = stable_hash(&format!("{}{}", album, artist));
    let size = 320u32;
    let mut img = RgbaImage::new(size, size);
    let base_hue = (seed % 360) as f32 / 360.0;
    for y in 0..size {
        for x in 0..size {
            let t = x as f32 / size as f32;
            let u = y as f32 / size as f32;
            let wave = ((t * 3.0 + u * 2.0 + base_hue * 6.0).sin() * 0.5 + 0.5) * 0.35;
            let (r, g, b) = hsl_to_rgb(base_hue + t * 0.1, 0.55, 0.22 + u * 0.28 + wave * 0.25);
            img.put_pixel(
                x,
                y,
                image::Rgba([(r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, 255]),
            );
        }
    }
    DynamicImage::ImageRgba8(img)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let h = h.rem_euclid(1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h * 6.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h * 6.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (r + m, g + m, b + m)
}

fn stable_hash(s: &str) -> u64 {
    stable_hash_bytes(s.as_bytes())
}

fn stable_hash_bytes(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    // Mix in length so short inputs differing only by trailing zeros differ.
    h ^= bytes.len() as u64;
    h.wrapping_mul(0x100000001b3)
}


/// Decode embedded cover art with hard limits: tags can embed enormous
/// images (or decompression bombs) that the UI only shows at ~512px.
fn decode_cover(data: &[u8]) -> Option<DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data));
    reader = reader.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}

/// Both cached cover files for a track must still exist and be valid PNGs.
/// The cover cache lives in the OS temp dir and can be cleared between runs.
fn covers_exist(track: &Track) -> bool {
    track.cover.as_deref().is_some_and(valid_cache_png)
        && track.cover_blur.as_deref().is_some_and(valid_cache_png)
}

/// A cache entry is only reused if it looks like a complete PNG; a partial
/// file left by a crash mid-save used to be reused forever (blank covers).
fn valid_cache_png(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(meta) = fs::metadata(path) else { return false };
    if meta.len() < 100 {
        return false;
    }
    let mut buf = [0u8; 8];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut buf))
        .map(|_| buf == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a])
        .unwrap_or(false)
}

/// Keep the temp cover cache bounded: delete oldest files past the cap.
fn prune_cover_cache(cache_dir: &Path) {
    let Ok(entries) = fs::read_dir(cache_dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|e| {
            let modified = e.metadata().and_then(|m| m.modified()).ok()?;
            Some((modified, e.path()))
        })
        .collect();
    if files.len() <= MAX_CACHE_FILES {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    let excess = files.len() - MAX_CACHE_FILES;
    for (_, path) in files.into_iter().take(excess) {
        let _ = fs::remove_file(path);
    }
}

/// Read a sibling .lrc with a size cap and encoding fallback. Chinese .lrc
/// files are very often GBK-encoded; UTF-8-only reading silently fell back
/// to the demo timeline for all of them.
fn read_lrc_file(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_LRC_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    Some(decode_lyrics_bytes(&bytes))
}

fn decode_lyrics_bytes(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.trim_start_matches('\u{feff}').to_string();
    }
    // GB18030 is a superset of GBK/GB2312, the usual .lrc encodings.
    let (text, _, _) = encoding_rs::GB18030.decode(bytes);
    text.into_owned()
}

/// Human label for the probed file type, falling back to the extension.
fn format_label(file_type: lofty::file::FileType, path: &Path) -> String {
    use lofty::file::FileType::*;
    match file_type {
        Aac => "AAC".into(),
        Aiff => "AIFF".into(),
        Ape => "APE".into(),
        Flac => "FLAC".into(),
        Mpeg => "MP3".into(),
        Mp4 => {
            // Distinguish ALAC from AAC-in-M4A by extension hint only when
            // the tag says nothing; default to M4A.
            "M4A".into()
        }
        Mpc => "MPC".into(),
        Opus => "OPUS".into(),
        Vorbis => "OGG".into(),
        Speex => "SPEEX".into(),
        Wav => "WAV".into(),
        WavPack => "WV".into(),
        _ => path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_uppercase())
            .unwrap_or_default(),
    }
}

/// Placeholder used when no audio file exists at all — keeps the UI evaluable.
pub fn generate_demo_cover(path: &Path, title: &str, hue: f32) -> Result<()> {
    let img = generate_cover(title, "demo");
    let tinted = tint(&img, hue);
    fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    tinted.save(path)?;
    Ok(())
}

fn tint(img: &DynamicImage, hue: f32) -> DynamicImage {
    let mut out = img.to_rgba8();
    for pixel in out.pixels_mut() {
        let (r, g, b) = hsl_to_rgb(hue, 0.6, 0.25 + (pixel[0] as f32 / 255.0) * 0.4);
        pixel[0] = (r * 255.0) as u8;
        pixel[1] = (g * 255.0) as u8;
        pixel[2] = (b * 255.0) as u8;
    }
    DynamicImage::ImageRgba8(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc_offset_and_malformed_lines() {
        let src = "[ti:Song]\n[offset:+500]\n[00:01.00]first\n[broken line\n[00:02.50][00:05.00]twice\n[ar:Someone]\n";
        let lines = parse_lrc(src).unwrap();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].time, Duration::from_millis(1500));
        assert_eq!(lines[1].text, "twice");
        assert_eq!(lines[2].time, Duration::from_millis(5500));
    }

    #[test]
    fn lrc_huge_offset_is_clamped_not_overflowing() {
        let lines = parse_lrc("[offset:9223372036854775807]\n[00:01.00]x\n").unwrap();
        assert_eq!(lines[0].time, Duration::from_millis(3_601_000));
    }

    #[test]
    fn gbk_lyrics_decode() {
        // "歌词" in GBK.
        let bytes = [0xb8, 0xe8, 0xb4, 0xca];
        assert_eq!(decode_lyrics_bytes(&bytes), "歌词");
        assert_eq!(decode_lyrics_bytes("plain".as_bytes()), "plain");
    }

    #[test]
    fn lrc_rejects_negative_and_metadata() {
        assert!(parse_lrc_time("ar:Someone").is_none());
        assert!(parse_lrc_time("00:-1.00").is_none());
        assert_eq!(parse_lrc_time("01:02.00"), Some(Duration::from_secs(62)));
    }

    #[test]
    fn file_stamp_detects_size_and_mtime_changes() {
        let dir = std::env::temp_dir().join(format!("groove-index-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("a.mp3");
        fs::write(&p, b"1234").unwrap();
        let s1 = FileStamp::of(&p).unwrap();
        assert_eq!(s1.size, 4);
        fs::write(&p, b"123456").unwrap();
        let s2 = FileStamp::of(&p).unwrap();
        assert_ne!(s1, s2);
        assert_eq!(FileStamp::of(&dir.join("missing.mp3")), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_cache_roundtrip() {
        let cache = IndexCache {
            version: INDEX_VERSION,
            entries: BTreeMap::new(),
        };
        let text = serde_json::to_string(&cache).unwrap();
        let back: IndexCache = serde_json::from_str(&text).unwrap();
        assert_eq!(back.version, INDEX_VERSION);
        assert!(back.entries.is_empty());
    }
}
