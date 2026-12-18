//! Downloads the built-in test voice models (issue #2: 曼波 / 牢大) into the models folder.
//!
//! The catalog is a static list so it works fully offline at scan time and only touches
//! the network when the user clicks the built-in models button. Files that already exist
//! are left untouched so a second click only fills in what is missing. The 牢大 model is
//! shipped as a zip and is extracted with its entries renamed to the preset name
//! (`model.pth` -> `<name>.pth`, `model.index` -> `<name>.index`) so the scanner can pair
//! the `.pth` with its `.index` even in a folder holding several models.

use crate::update_check::http_download_file;
use std::fs;
use std::path::Path;

const MODEL_MAX_BYTES: u64 = 512 * 1024 * 1024;
const OFFICIAL_HF_HOST: &str = "huggingface.co";
const MIRROR_HF_HOST: &str = "hf-mirror.com";
const OFFICIAL_HF_PREFIX: &str = "https://huggingface.co";
const MIRROR_HF_PREFIX: &str = "https://hf-mirror.com";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PresetModelSpec {
    /// Display name and target file stem, e.g. `曼波` -> `曼波.pth` / `曼波.index`.
    pub name: &'static str,
    /// Direct `.pth` download (alternative to `zip_url`).
    pub pth_url: Option<&'static str>,
    /// Direct `.index` download (alternative to `zip_url`).
    pub index_url: Option<&'static str>,
    /// Zip download containing the `.pth` (+ optional `.index`); entries are renamed on extract.
    pub zip_url: Option<&'static str>,
}

pub(crate) const PRESET_MODELS: &[PresetModelSpec] = &[
    PresetModelSpec {
        name: "曼波",
        pth_url: Some(
            "https://huggingface.co/chaye741/RVC-Voice-Models/resolve/main/weights/卡通-曼波.pth",
        ),
        index_url: Some(
            "https://huggingface.co/chaye741/RVC-Voice-Models/resolve/main/indices/卡通-曼波.index",
        ),
        zip_url: None,
    },
    PresetModelSpec {
        name: "牢大",
        pth_url: None,
        index_url: None,
        zip_url: Some("https://huggingface.co/arjkptofa/BBYKOBE/resolve/main/BBYKOBE.zip"),
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PresetModelReport {
    pub downloaded: usize,
    pub skipped: usize,
    pub failed: Vec<String>,
}

/// Rewrites official HuggingFace URLs to the China mirror endpoint when enabled.
pub(crate) fn resolve_preset_url(url: &str, use_china_mirror: bool) -> String {
    if use_china_mirror {
        if let Some(rest) = url.strip_prefix(OFFICIAL_HF_PREFIX) {
            return format!("{MIRROR_HF_PREFIX}{rest}");
        }
    }
    url.to_string()
}

/// `Ok(true)` means the model was fetched; `Ok(false)` means it was already present.
pub(crate) fn download_preset_models(
    dest_dir: &Path,
    use_china_mirror: bool,
    mut progress: impl FnMut(usize, usize),
) -> Result<PresetModelReport, String> {
    fs::create_dir_all(dest_dir).map_err(|e| format!("Failed to create models folder: {e}"))?;
    let total: usize = PRESET_MODELS
        .iter()
        .map(|spec| {
            usize::from(spec.pth_url.is_some())
                + usize::from(spec.index_url.is_some())
                + usize::from(spec.zip_url.is_some())
        })
        .sum();
    let mut report = PresetModelReport {
        downloaded: 0,
        skipped: 0,
        failed: Vec::new(),
    };
    progress(0, total);
    let mut done = 0usize;
    for spec in PRESET_MODELS {
        let units = usize::from(spec.pth_url.is_some())
            + usize::from(spec.index_url.is_some())
            + usize::from(spec.zip_url.is_some());
        let result = ensure_preset_model(dest_dir, spec, use_china_mirror, |file_done| {
            progress(done + file_done, total);
        });
        match result {
            Ok(true) => report.downloaded += 1,
            Ok(false) => report.skipped += 1,
            Err(_) => report.failed.push(spec.name.to_string()),
        }
        done += units;
        progress(done, total);
    }
    Ok(report)
}

/// `Ok(true)` means something new was written. `Ok(false)` means everything was already there.
fn ensure_preset_model(
    dest_dir: &Path,
    spec: &PresetModelSpec,
    use_china_mirror: bool,
    mut progress: impl FnMut(usize),
) -> Result<bool, String> {
    let pth_dst = dest_dir.join(format!("{}.pth", spec.name));
    let index_dst = dest_dir.join(format!("{}.index", spec.name));
    if let Some(zip_url) = spec.zip_url {
        if pth_dst.is_file() {
            return Ok(false);
        }
        let tmp_zip = dest_dir.join(format!(".{}.zip.downloading", spec.name));
        let url = resolve_preset_url(zip_url, use_china_mirror);
        let result = (|| -> Result<(), String> {
            http_download_file(
                &url,
                env!("CARGO_PKG_VERSION"),
                &tmp_zip,
                MODEL_MAX_BYTES,
                |_, _| {},
            )
            .inspect_err(|_| {
                let _ = fs::remove_file(&tmp_zip);
            })?;
            if !tmp_zip.is_file() {
                let _ = fs::remove_file(&tmp_zip);
                return Err("Downloaded preset model zip was empty.".into());
            }
            extract_preset_zip(&tmp_zip, spec.name, dest_dir)?;
            Ok(())
        })();
        let _ = fs::remove_file(&tmp_zip);
        result?;
        progress(1);
        if !pth_dst.is_file() {
            return Err(format!(
                "Zip for {} contained no usable .pth model.",
                spec.name
            ));
        }
        return Ok(true);
    }
    let mut wrote_any = false;
    let mut units = 0usize;
    for (url, dst) in [(spec.pth_url, &pth_dst), (spec.index_url, &index_dst)] {
        let Some(url) = url else { continue };
        units += 1;
        if dst.is_file() {
            progress(units);
            continue;
        }
        let tmp_path = dest_dir.join(format!(
            ".{}.downloading",
            dst.file_name().and_then(|n| n.to_str()).unwrap_or("model")
        ));
        let resolved = resolve_preset_url(url, use_china_mirror);
        let result = (|| -> Result<(), String> {
            let expected_ext = dst
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("pth")
                .to_ascii_lowercase();
            if !is_allowed_model_url(&resolved, &expected_ext) {
                return Err("Preset model URL failed the safety check.".into());
            }
            http_download_file(
                &resolved,
                env!("CARGO_PKG_VERSION"),
                &tmp_path,
                MODEL_MAX_BYTES,
                |_, _| {},
            )
            .inspect_err(|_| {
                let _ = fs::remove_file(&tmp_path);
            })?;
            if let Err(err) = fs::rename(&tmp_path, dst) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("Failed to save preset model: {err}"));
            }
            Ok(())
        })();
        let _ = fs::remove_file(&tmp_path);
        result?;
        wrote_any = true;
        progress(units);
    }
    if pth_dst.is_file() {
        Ok(wrote_any)
    } else {
        Err(format!("Failed to download preset model {}.", spec.name))
    }
}

/// Maps a zip entry name to the final preset file name: any `.pth` entry becomes
/// `<preset>.pth`, any `.index` entry becomes `<preset>.index`; everything else is ignored.
pub(crate) fn map_zip_entry_to_preset_name(entry_name: &str, preset_name: &str) -> Option<String> {
    let raw = entry_name.split(['\\', '/']).next_back().unwrap_or("");
    if raw.is_empty() || raw.starts_with("._") {
        return None;
    }
    if entry_name.contains("..") {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if let Some(stripped) = lower.strip_suffix(".pth") {
        if stripped.is_empty() {
            return None;
        }
        Some(format!("{preset_name}.pth"))
    } else if let Some(stripped) = lower.strip_suffix(".index") {
        if stripped.is_empty() {
            return None;
        }
        Some(format!("{preset_name}.index"))
    } else {
        None
    }
}

fn is_allowed_model_url(url: &str, expect_ext: &str) -> bool {
    let rest = url.strip_prefix("https://").unwrap_or("");
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next().unwrap_or(host);
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let host_ok =
        host.eq_ignore_ascii_case(OFFICIAL_HF_HOST) || host.eq_ignore_ascii_case(MIRROR_HF_HOST);
    let ext_ok = path
        .rsplit('/')
        .next()
        .map(|file| {
            file.to_ascii_lowercase()
                .ends_with(&format!(".{expect_ext}"))
        })
        .unwrap_or(false);
    host_ok && !path.contains("..") && ext_ok
}

/// Extracts the `.pth` / `.index` entries from a downloaded preset zip, renamed to the
/// preset name, without overwriting files that already exist in `dest_dir`.
fn extract_preset_zip(zip_path: &Path, preset_name: &str, dest_dir: &Path) -> Result<(), String> {
    let file = fs::File::open(zip_path)
        .map_err(|e| format!("Failed to open {}: {e}", zip_path.display()))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Invalid preset model zip: {e}"))?;
    for i in 0..archive.len() {
        let dst_name = {
            let entry = match archive.by_index_raw(i) {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            match map_zip_entry_to_preset_name(entry.name(), preset_name) {
                Some(name) => name,
                None => continue,
            }
        };
        let dst = dest_dir.join(&dst_name);
        if dst.is_file() {
            continue;
        }
        let tmp = dest_dir.join(format!(".{dst_name}.extracting"));
        let result = (|| -> Result<(), String> {
            let mut entry = archive
                .by_index(i)
                .map_err(|e| format!("Failed to read preset zip entry: {e}"))?;
            if entry.is_dir() {
                return Ok(());
            }
            if entry.enclosed_name().is_none() {
                return Err("Preset zip entry failed the path safety check.".into());
            }
            let mut out =
                fs::File::create(&tmp).map_err(|e| format!("Failed to create file: {e}"))?;
            std::io::copy(&mut entry, &mut out)
                .map_err(|e| format!("Failed to extract {dst_name}: {e}"))?;
            out.sync_all().ok();
            drop(out);
            fs::rename(&tmp, &dst).map_err(|e| format!("Failed to save {dst_name}: {e}"))?;
            Ok(())
        })();
        let _ = fs::remove_file(&tmp);
        result?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    #[test]
    fn catalog_contains_manbo_and_laoda_with_valid_urls() {
        assert_eq!(PRESET_MODELS.len(), 2);
        let manbo = PRESET_MODELS
            .iter()
            .find(|m| m.name == "曼波")
            .expect("曼波 in catalog");
        let laoda = PRESET_MODELS
            .iter()
            .find(|m| m.name == "牢大")
            .expect("牢大 in catalog");

        let manbo_pth = manbo.pth_url.expect("曼波 direct pth url");
        let manbo_idx = manbo.index_url.expect("曼波 direct index url");
        assert!(manbo.zip_url.is_none());
        assert!(
            is_allowed_model_url(manbo_pth, "pth"),
            "bad pth url: {manbo_pth}"
        );
        assert!(
            is_allowed_model_url(manbo_idx, "index"),
            "bad index url: {manbo_idx}"
        );
        assert!(manbo_pth.ends_with(".pth"));
        assert!(manbo_idx.ends_with(".index"));

        let laoda_zip = laoda.zip_url.expect("牢大 zip url");
        assert!(laoda.pth_url.is_none() && laoda.index_url.is_none());
        assert!(
            is_allowed_model_url(laoda_zip, "zip"),
            "bad zip url: {laoda_zip}"
        );
        assert!(laoda_zip.starts_with("https://huggingface.co/"));
    }

    #[test]
    fn mirror_rewrite_and_url_guard() {
        assert_eq!(
            resolve_preset_url("https://huggingface.co/a/b.zip", true),
            "https://hf-mirror.com/a/b.zip"
        );
        assert_eq!(
            resolve_preset_url("https://huggingface.co/a/b.zip", false),
            "https://huggingface.co/a/b.zip"
        );
        assert_eq!(
            resolve_preset_url("https://example.com/a.zip", true),
            "https://example.com/a.zip"
        );
        assert!(!is_allowed_model_url(
            "http://huggingface.co/x/model.pth",
            "pth"
        ));
        assert!(!is_allowed_model_url(
            "https://evil.example/x/model.pth",
            "pth"
        ));
        assert!(!is_allowed_model_url(
            "https://huggingface.co/x/../model.pth",
            "pth"
        ));
        assert!(!is_allowed_model_url(
            "https://huggingface.co/x/model.onnx",
            "pth"
        ));
        assert!(is_allowed_model_url(
            "https://hf-mirror.com/arjkptofa/BBYKOBE/resolve/main/BBYKOBE.zip",
            "zip"
        ));
    }

    #[test]
    fn zip_entries_map_to_preset_names_and_reject_traversal() {
        assert_eq!(
            map_zip_entry_to_preset_name("model.pth", "牢大").as_deref(),
            Some("牢大.pth")
        );
        assert_eq!(
            map_zip_entry_to_preset_name("model.index", "牢大").as_deref(),
            Some("牢大.index")
        );
        // Mapping is name-agnostic: any single .pth/.index entry lands on the preset name.
        assert_eq!(
            map_zip_entry_to_preset_name("BBYKOBE/BBYKOBE.pth", "牢大").as_deref(),
            Some("牢大.pth")
        );
        assert_eq!(
            map_zip_entry_to_preset_name("nested/dir/added_ivf_x.index", "曼波").as_deref(),
            Some("曼波.index")
        );
        assert_eq!(map_zip_entry_to_preset_name("metadata.json", "牢大"), None);
        assert_eq!(
            map_zip_entry_to_preset_name("__MACOSX/._model.pth", "牢大"),
            None
        );
        assert_eq!(map_zip_entry_to_preset_name("._model.pth", "牢大"), None);
        assert_eq!(map_zip_entry_to_preset_name("dir/", "牢大"), None);
        assert_eq!(map_zip_entry_to_preset_name("", "牢大"), None);
        assert_eq!(map_zip_entry_to_preset_name("../../evil.pth", "牢大"), None);
        assert_eq!(map_zip_entry_to_preset_name(".pth", "牢大"), None);
        assert_eq!(map_zip_entry_to_preset_name(".index", "牢大"), None);
    }

    #[test]
    fn extracts_zip_renamed_to_preset_name_without_overwrite() {
        let tmp =
            std::env::temp_dir().join(format!("easy-rvc-preset-models-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let zip_path = tmp.join("BBYKOBE.zip");
        {
            let file = fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            writer.start_file("model.pth", opts).unwrap();
            writer.write_all(b"fake-pth").unwrap();
            writer.start_file("model.index", opts).unwrap();
            writer.write_all(b"fake-index").unwrap();
            writer.start_file("metadata.json", opts).unwrap();
            writer.write_all(b"{}").unwrap();
            writer.finish().unwrap();
        }
        extract_preset_zip(&zip_path, "牢大", &tmp).unwrap();
        assert_eq!(fs::read(tmp.join("牢大.pth")).unwrap(), b"fake-pth");
        assert_eq!(fs::read(tmp.join("牢大.index")).unwrap(), b"fake-index");
        assert!(!tmp.join("metadata.json").exists());

        // Existing files must never be overwritten by a re-extract.
        fs::write(tmp.join("牢大.pth"), b"old").unwrap();
        extract_preset_zip(&zip_path, "牢大", &tmp).unwrap();
        assert_eq!(fs::read(tmp.join("牢大.pth")).unwrap(), b"old");

        let _ = fs::remove_dir_all(&tmp);
    }
}
