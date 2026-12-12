//! Downloads the default Soundpad catalog into the user's sound folder.
//!
//! The catalog is the public `meme_sounds.json` list (`name` + `url`). Files that
//! already exist are left untouched so a second click only fills in what is missing.

use crate::update_check::{http_download_file, http_get_text};
use std::fs;
use std::path::Path;

pub(crate) const PRESET_CATALOG_URL: &str =
    "https://raw.githubusercontent.com/lumia1998/koishi-plugin-audiomeme/main/meme_sounds.json";

const CATALOG_MAX_BYTES: usize = 1024 * 1024;
const CLIP_MAX_BYTES: u64 = 32 * 1024 * 1024;
const ALLOWED_EXTS: &[&str] = &["wav", "mp3", "flac", "ogg", "m4a"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PresetClip {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PresetDownloadReport {
    pub downloaded: usize,
    pub skipped: usize,
    pub failed: usize,
}

pub(crate) fn parse_preset_catalog(text: &str) -> Result<Vec<PresetClip>, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("Preset list is not valid JSON: {e}"))?;
    let items = value
        .as_array()
        .ok_or_else(|| "Preset list is not a JSON array.".to_string())?;
    let mut clips = Vec::with_capacity(items.len());
    for item in items {
        let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(url) = item.get("url").and_then(|v| v.as_str()) else {
            continue;
        };
        let name = sanitize_clip_name(name);
        if name.is_empty() || !is_allowed_clip_url(url) {
            continue;
        }
        clips.push(PresetClip {
            name,
            url: url.to_string(),
        });
    }
    if clips.is_empty() {
        return Err("Preset list contained no downloadable clips.".into());
    }
    Ok(clips)
}

pub(crate) fn preset_clip_filename(clip: &PresetClip) -> Option<String> {
    let ext = clip_extension(&clip.url)?;
    Some(format!("{}.{}", clip.name, ext))
}

/// Writes missing catalog clips into `dest_dir`. Existing files count as skipped.
pub(crate) fn download_preset_sounds(dest_dir: &Path) -> Result<PresetDownloadReport, String> {
    fs::create_dir_all(dest_dir).map_err(|e| format!("Failed to create sound folder: {e}"))?;
    let catalog = http_get_text(PRESET_CATALOG_URL, env!("CARGO_PKG_VERSION"), CATALOG_MAX_BYTES)?;
    let clips = parse_preset_catalog(&catalog)?;
    let mut report = PresetDownloadReport {
        downloaded: 0,
        skipped: 0,
        failed: 0,
    };
    for clip in &clips {
        match download_one(dest_dir, clip) {
            Ok(true) => report.downloaded += 1,
            Ok(false) => report.skipped += 1,
            Err(_) => report.failed += 1,
        }
    }
    if report.downloaded == 0 && report.skipped == 0 {
        return Err("None of the preset clips could be downloaded.".into());
    }
    Ok(report)
}

/// `Ok(true)` means a new file was written. `Ok(false)` means it was already there.
fn download_one(dest_dir: &Path, clip: &PresetClip) -> Result<bool, String> {
    let file_name = preset_clip_filename(clip).ok_or_else(|| "Unsupported clip URL.".to_string())?;
    let final_path = dest_dir.join(&file_name);
    if final_path.is_file() {
        return Ok(false);
    }
    let tmp_path = dest_dir.join(format!("{file_name}.downloading"));
    let mut downloaded: u64 = 0;
    let result = http_download_file(&clip.url, env!("CARGO_PKG_VERSION"), &tmp_path, |got, _| {
        downloaded = got;
    });
    if let Err(err) = result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if downloaded == 0 || downloaded > CLIP_MAX_BYTES {
        let _ = fs::remove_file(&tmp_path);
        return Err("Downloaded clip was empty or too large.".into());
    }
    if final_path.exists() {
        let _ = fs::remove_file(&tmp_path);
        return Ok(false);
    }
    if let Err(err) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to save clip: {err}"));
    }
    Ok(true)
}

fn sanitize_clip_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_dash = false;
    for ch in name.chars() {
        let ok = ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_');
        if ok {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 80 {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

fn is_allowed_clip_url(url: &str) -> bool {
    let rest = url.strip_prefix("https://").unwrap_or("");
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next().unwrap_or(host);
    host.eq_ignore_ascii_case("www.myinstants.com")
        && path.starts_with("media/sounds/")
        && !path.contains("..")
        && clip_extension(url).is_some()
}

fn clip_extension(url: &str) -> Option<&'static str> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = Path::new(path).extension()?.to_str()?;
    ALLOWED_EXTS
        .iter()
        .copied()
        .find(|allowed| ext.eq_ignore_ascii_case(allowed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_catalog_and_drops_unsafe_entries() {
        let text = r#"[
            {"name":"bruh","url":"https://www.myinstants.com/media/sounds/movie_1.mp3"},
            {"name":"../escape","url":"https://www.myinstants.com/media/sounds/nope.mp3"},
            {"name":"offsite","url":"https://evil.example/media/sounds/x.mp3"},
            {"name":"traversal","url":"https://www.myinstants.com/media/sounds/../secret.mp3"},
            {"name":"script","url":"https://www.myinstants.com/media/sounds/page.html"},
            {"name":"weird name!","url":"https://www.myinstants.com/media/sounds/a.wav?x=1"}
        ]"#;
        let clips = parse_preset_catalog(text).unwrap();
        assert_eq!(clips.len(), 3);
        assert_eq!(clips[1].name, "escape");
        assert_eq!(preset_clip_filename(&clips[1]).as_deref(), Some("escape.mp3"));
        assert_eq!(clips[0].name, "bruh");
        assert_eq!(preset_clip_filename(&clips[0]).as_deref(), Some("bruh.mp3"));
        assert_eq!(clips[2].name, "weird-name");
        assert_eq!(preset_clip_filename(&clips[2]).as_deref(), Some("weird-name.wav"));
    }

    #[test]
    fn empty_catalog_is_an_error() {
        let err = parse_preset_catalog("[]").unwrap_err();
        assert!(err.contains("no downloadable"));
    }
}
