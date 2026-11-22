use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug)]
pub struct Video {
    pub path: PathBuf,
    pub seconds: f64,
}

#[derive(Deserialize)]
struct Probe {
    format: ProbeFormat,
}

#[derive(Deserialize)]
struct ProbeFormat {
    duration: String,
}

/// Probes supported video files directly inside `directory` using `ffprobe`.
///
/// Files with unreadable durations are reported and skipped. Returns an error
/// if probing cannot start or no usable video remains; does not recurse.
pub fn scan(directory: &Path, ffprobe: &Path) -> Result<Vec<Video>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(directory).context("Cannot read video directory")? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        let is_video = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "mkv" | "mp4" | "m4v" | "avi" | "mov" | "mpg" | "mpeg" | "m2ts" | "ts" | "webm"
            )
        });
        if is_video {
            paths.push(path);
        }
    }
    paths.sort();
    if paths.is_empty() {
        bail!("No supported video files found in {}", directory.display());
    }
    let mut videos = Vec::new();
    for path in paths {
        let output = Command::new(ffprobe)
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration",
                "-of",
                "json",
            ])
            .arg(&path)
            .output()
            .with_context(|| {
                format!(
                    "Cannot run {}; install ffprobe or specify --ffprobe",
                    ffprobe.display()
                )
            })?;
        if !output.status.success() {
            eprintln!(
                "Warning: cannot probe {}: {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
            continue;
        }
        match parse_duration(&output.stdout) {
            Ok(seconds) => videos.push(Video { path, seconds }),
            Err(error) => eprintln!("Warning: cannot probe {}: {error:#}", path.display()),
        }
    }
    if videos.is_empty() {
        bail!("No video files had a readable duration");
    }
    Ok(videos)
}

/// Parses an ffprobe JSON response into a positive, finite duration in seconds.
fn parse_duration(json: &[u8]) -> Result<f64> {
    let probe: Probe = serde_json::from_slice(json).context("Invalid ffprobe output")?;
    let seconds: f64 = probe
        .format
        .duration
        .parse()
        .context("Invalid video duration")?;
    if !seconds.is_finite() || seconds <= 0.0 {
        bail!("Video duration must be positive and finite");
    }
    Ok(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Checks valid durations and rejects missing, nonnumeric, or zero values.
    #[test]
    fn parses_and_validates_duration() {
        assert_eq!(
            parse_duration(br#"{"format":{"duration":"120.5"}}"#).unwrap(),
            120.5
        );
        assert!(parse_duration(br#"{"format":{"duration":"N/A"}}"#).is_err());
        assert!(parse_duration(br#"{"format":{"duration":"0"}}"#).is_err());
        assert!(parse_duration(br#"{"format":{}}"#).is_err());
    }
}
