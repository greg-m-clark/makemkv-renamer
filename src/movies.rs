use crate::{naming, video::Video, yes};
use anyhow::{Context, Result, bail};
use chrono::{Duration as ChronoDuration, Timelike, Utc};
use flate2::read::GzDecoder;
use reqwest::blocking::Client;
use serde::Deserialize;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const MAX_MATCHES: usize = 20;
const MAX_CACHE_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

#[derive(Debug, Deserialize)]
struct ExportMovie {
    id: u64,
    original_title: String,
}

#[derive(Debug)]
pub struct Candidate {
    id: u64,
    title_score: f64,
}

#[derive(Debug, Deserialize)]
struct MovieDetails {
    title: String,
    release_date: Option<String>,
    runtime: Option<u32>,
}

#[derive(Debug)]
pub struct Match {
    pub title: String,
    pub year: Option<String>,
    pub runtime: Option<u32>,
    pub title_score: f64,
    pub score: f64,
    pub video_index: Option<usize>,
}

pub fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent(concat!("makemkv-renamer/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(120))
        .build()?)
}

pub fn ensure_cache(client: &Client, cache_dir: &Path) -> Result<PathBuf> {
    let path = cache_dir.join("movie_ids.json");
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() => Some(metadata),
        Ok(_) => bail!("Cache path is not a file: {}", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).context("Cannot inspect movie cache"),
    };
    let stale = match &metadata {
        None => true,
        Some(metadata) => {
            let modified = metadata
                .modified()
                .context("Cannot determine movie cache age")?;
            SystemTime::now()
                .duration_since(modified)
                .unwrap_or_default()
                >= MAX_CACHE_AGE
        }
    };
    if stale {
        if metadata.is_none() {
            println!("No TMDB movie export is cached.");
        } else {
            println!("The TMDB movie export is at least 30 days old.");
        }
        if yes("Download the latest TMDB movie export? [y/N] ")? {
            download(client, cache_dir, &path)?;
        } else if metadata.is_none() {
            bail!("A local TMDB movie export is required");
        } else {
            println!("Using the existing cached export.");
        }
    }
    Ok(path)
}

fn download(client: &Client, cache_dir: &Path, path: &Path) -> Result<()> {
    std::fs::create_dir_all(cache_dir).context("Cannot create cache directory")?;
    let now = Utc::now();
    let first_date = if now.hour() < 8 {
        now.date_naive() - ChronoDuration::days(1)
    } else {
        now.date_naive()
    };
    for day in 0..7 {
        let date = first_date - ChronoDuration::days(day);
        let url = format!(
            "https://files.tmdb.org/p/exports/movie_ids_{}.json.gz",
            date.format("%m_%d_%Y")
        );
        println!("Downloading export for {date}...");
        let response = client
            .get(&url)
            .send()
            .context("Failed to download TMDB export")?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            continue;
        }
        let response = response
            .error_for_status()
            .context("TMDB export download failed")?;
        let mut temp = tempfile::NamedTempFile::new_in(cache_dir)
            .context("Cannot create temporary cache file")?;
        {
            let mut reader = BufReader::new(GzDecoder::new(response));
            let mut writer = BufWriter::new(temp.as_file_mut());
            let mut line = String::new();
            let mut count = 0usize;
            loop {
                line.clear();
                if reader
                    .read_line(&mut line)
                    .context("Cannot decompress TMDB export")?
                    == 0
                {
                    break;
                }
                let _: ExportMovie = serde_json::from_str(&line)
                    .with_context(|| format!("Invalid TMDB export record at line {}", count + 1))?;
                writer.write_all(line.as_bytes())?;
                count += 1;
            }
            if count == 0 {
                bail!("Downloaded TMDB export is empty");
            }
            writer.flush().context("Cannot write TMDB export")?;
        }
        temp.as_file()
            .sync_all()
            .context("Cannot sync TMDB export")?;
        temp.persist(path)
            .map_err(|e| e.error)
            .context("Cannot replace TMDB cache")?;
        println!("Cached TMDB export for {date}.");
        return Ok(());
    }
    bail!("No TMDB export was available for the past seven days");
}

pub fn search(path: &Path, query: &str) -> Result<Vec<Candidate>> {
    let reader = BufReader::new(std::fs::File::open(path).context("Cannot open TMDB export")?);
    let query = naming::normalize(query);
    let mut best: Vec<Candidate> = Vec::new();
    for (index, line) in reader.lines().enumerate() {
        let line = line.with_context(|| format!("Cannot read TMDB export line {}", index + 1))?;
        let movie: ExportMovie = serde_json::from_str(&line)
            .with_context(|| format!("Invalid TMDB export record at line {}", index + 1))?;
        let title = naming::normalize(&movie.original_title);
        if title.is_empty() {
            continue;
        }
        let title_score = rapidfuzz::fuzz::ratio(query.chars(), title.chars());
        if best.len() < MAX_MATCHES || title_score > best.last().unwrap().title_score {
            best.push(Candidate {
                id: movie.id,
                title_score,
            });
            best.sort_by(|a, b| {
                b.title_score
                    .total_cmp(&a.title_score)
                    .then_with(|| a.id.cmp(&b.id))
            });
            best.truncate(MAX_MATCHES);
        }
    }
    Ok(best)
}

fn score(title_score: f64, runtime: Option<u32>, videos: &[Video]) -> (f64, Option<usize>) {
    let Some(runtime) = runtime.filter(|r| *r > 0) else {
        return (title_score * 0.8, None);
    };
    let closest = videos.iter().enumerate().min_by(|(_, a), (_, b)| {
        (a.seconds - f64::from(runtime) * 60.0)
            .abs()
            .total_cmp(&(b.seconds - f64::from(runtime) * 60.0).abs())
    });
    match closest {
        Some((index, video)) => {
            let difference_minutes = (video.seconds / 60.0 - f64::from(runtime)).abs();
            let runtime_score = (1.0 - difference_minutes / 30.0).clamp(0.0, 1.0);
            (title_score * 0.8 + runtime_score * 0.2, Some(index))
        }
        None => (title_score * 0.8, None),
    }
}

pub fn details(
    client: &Client,
    token: &str,
    candidates: Vec<Candidate>,
    videos: &[Video],
) -> Result<Vec<Match>> {
    details_from_base(
        client,
        "https://api.themoviedb.org",
        token,
        candidates,
        videos,
    )
}

fn details_from_base(
    client: &Client,
    base: &str,
    token: &str,
    candidates: Vec<Candidate>,
    videos: &[Video],
) -> Result<Vec<Match>> {
    let mut matches = Vec::new();
    for candidate in candidates {
        let response = client
            .get(format!("{base}/3/movie/{}", candidate.id))
            .bearer_auth(token)
            .send()
            .with_context(|| format!("Could not retrieve TMDB movie {}", candidate.id))?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            eprintln!(
                "Warning: TMDB movie {} no longer exists; skipping it",
                candidate.id
            );
            continue;
        }
        let details: MovieDetails = response
            .error_for_status()
            .with_context(|| format!("TMDB movie {} request failed", candidate.id))?
            .json()
            .with_context(|| format!("Invalid response for TMDB movie {}", candidate.id))?;
        let year = details
            .release_date
            .as_deref()
            .and_then(|date| date.get(..4))
            .filter(|year| naming::valid_year(year))
            .map(str::to_owned);
        let runtime = details.runtime.filter(|r| *r > 0);
        let (score, video_index) = score(candidate.title_score, runtime, videos);
        matches.push(Match {
            title: details.title,
            year,
            runtime,
            title_score: candidate.title_score,
            score,
            video_index,
        });
    }
    matches.sort_by(|a, b| b.score.total_cmp(&a.score));
    if matches.is_empty() {
        bail!("None of the matching movies could be retrieved from TMDB");
    }
    Ok(matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking_uses_closest_runtime_and_handles_missing_runtime() {
        let videos = vec![
            Video {
                path: "short.mkv".into(),
                seconds: 600.0,
            },
            Video {
                path: "film.mkv".into(),
                seconds: 7200.0,
            },
        ];
        let (exact, selected) = score(0.9, Some(120), &videos);
        assert_eq!(selected, Some(1));
        assert!((exact - 0.92).abs() < 1e-10);
        assert!(score(0.9, Some(90), &videos).0 < exact);
        assert_eq!(score(1.0, None, &videos), (0.8, None));
    }

    #[test]
    fn search_streams_export_and_ranks_title_similarity() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, r#"{{"id":1,"original_title":"Different"}}"#).unwrap();
        writeln!(file, r#"{{"id":2,"original_title":"The Matrix"}}"#).unwrap();
        let found = search(file.path(), "the matrix").unwrap();
        assert_eq!(found[0].id, 2);
        assert_eq!(found[0].title_score, 1.0);
    }

    #[test]
    fn invalid_cache_is_reported() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, "bad json").unwrap();
        assert!(search(file.path(), "title").is_err());
    }

    #[test]
    fn details_use_api_year_runtime_and_closest_video() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            while !request.ends_with(b"\r\n\r\n") {
                let count = stream.read(&mut buffer).unwrap();
                assert!(count > 0);
                request.extend_from_slice(&buffer[..count]);
            }
            let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
            assert!(request.starts_with("get /3/movie/42 "));
            assert!(request.contains("authorization: bearer test-token"));
            let body = r#"{"title":"Movie","release_date":"2001-02-03","runtime":120}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });
        let videos = vec![
            Video {
                path: "extra.mkv".into(),
                seconds: 600.0,
            },
            Video {
                path: "feature.mkv".into(),
                seconds: 7200.0,
            },
        ];
        let matches = details_from_base(
            &client().unwrap(),
            &base,
            "test-token",
            vec![Candidate {
                id: 42,
                title_score: 1.0,
            }],
            &videos,
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(matches[0].year.as_deref(), Some("2001"));
        assert_eq!(matches[0].runtime, Some(120));
        assert_eq!(matches[0].video_index, Some(1));
        assert_eq!(matches[0].score, 1.0);
    }
}
