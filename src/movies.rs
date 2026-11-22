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
const MAX_CHOICES: usize = 10;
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
    matched_title: String,
}

#[derive(Deserialize)]
struct SearchResponse {
    results: Vec<SearchMovie>,
}

#[derive(Deserialize)]
struct SearchMovie {
    id: u64,
    title: String,
    original_title: String,
}

#[derive(Debug, Deserialize)]
struct MovieDetails {
    title: String,
    release_date: Option<String>,
    runtime: Option<u32>,
    credits: Credits,
    alternative_titles: AlternativeTitles,
    translations: Translations,
}

#[derive(Debug, Deserialize)]
struct AlternativeTitles {
    titles: Vec<TranslatedTitle>,
}

#[derive(Debug, Deserialize)]
struct Translations {
    translations: Vec<Translation>,
}

#[derive(Debug, Deserialize)]
struct Translation {
    data: TranslatedTitle,
}

#[derive(Debug, Deserialize)]
struct TranslatedTitle {
    title: String,
}

#[derive(Debug, Deserialize)]
struct Credits {
    cast: Vec<CastMember>,
    crew: Vec<CrewMember>,
}

#[derive(Debug, Deserialize)]
struct CastMember {
    name: String,
    order: u32,
}

#[derive(Debug, Deserialize)]
struct CrewMember {
    name: String,
    job: String,
}

#[derive(Debug)]
pub struct Match {
    pub title: String,
    pub year: Option<String>,
    pub runtime: Option<u32>,
    pub title_score: f64,
    pub runtime_closeness: Option<f64>,
    pub score: f64,
    pub video_index: Option<usize>,
    pub directors: Vec<String>,
    pub cast: Vec<String>,
    pub matched_title: String,
}

/// Creates the HTTP client used for TMDB requests, with a user agent and timeout.
pub fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent(concat!("makemkv-renamer/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(120))
        .build()?)
}

/// Returns the cached movie export, prompting to download if missing or 30 days old.
///
/// Declining a refresh retains the existing file; declining an initial download
/// returns an error.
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

/// Downloads and validates a recent TMDB gzip export before replacing the cache.
///
/// Tries up to seven dates, beginning with the expected latest available date;
/// a missing export advances to the previous day, while other failures are errors.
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

/// Streams the local JSON-lines export and returns up to 20 best original-title matches.
///
/// Candidates are sorted by descending normalized title similarity, then movie
/// ID. Invalid or unreadable records produce an error.
pub fn search(path: &Path, query: &str) -> Result<Vec<Candidate>> {
    let reader = BufReader::new(std::fs::File::open(path).context("Cannot open TMDB export")?);
    let query = naming::normalize(query);
    let mut best: Vec<Candidate> = Vec::new();
    for (index, line) in reader.lines().enumerate() {
        let line = line.with_context(|| format!("Cannot read TMDB export line {}", index + 1))?;
        let movie: ExportMovie = serde_json::from_str(&line)
            .with_context(|| format!("Invalid TMDB export record at line {}", index + 1))?;
        if naming::normalize(&movie.original_title).is_empty() {
            continue;
        }
        let title_score = similarity(&query, &movie.original_title);
        if best.len() < MAX_MATCHES || title_score > best.last().unwrap().title_score {
            best.push(Candidate {
                id: movie.id,
                title_score,
                matched_title: movie.original_title,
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

/// Computes fuzzy similarity between an already normalized query and a title.
fn similarity(normalized_query: &str, title: &str) -> f64 {
    rapidfuzz::fuzz::ratio(normalized_query.chars(), naming::normalize(title).chars())
}

/// Combines the first TMDB movie-search page with local candidates by movie ID.
///
/// For duplicate IDs, retains the highest title similarity and its matching
/// title. Authentication, network, and response errors are returned.
pub fn search_api(
    client: &Client,
    token: &str,
    query: &str,
    local: Vec<Candidate>,
) -> Result<Vec<Candidate>> {
    search_api_from_base(client, "https://api.themoviedb.org", token, query, local)
}

/// Searches the given API base URL and merges results with local candidates.
///
/// API candidates keep their response order, followed by any local-only
/// candidates. The configurable base also allows requests to a test server.
fn search_api_from_base(
    client: &Client,
    base: &str,
    token: &str,
    query: &str,
    local: Vec<Candidate>,
) -> Result<Vec<Candidate>> {
    let response: SearchResponse = client
        .get(format!("{base}/3/search/movie"))
        .query(&[("query", query)])
        .bearer_auth(token)
        .send()
        .context("TMDB movie search failed")?
        .error_for_status()
        .context("TMDB movie search failed")?
        .json()
        .context("Invalid TMDB movie search response")?;
    let normalized_query = naming::normalize(query);
    let mut candidates: Vec<Candidate> = Vec::new();
    for movie in response.results {
        let mut candidate = Candidate {
            id: movie.id,
            title_score: 0.0,
            matched_title: movie.title.clone(),
        };
        for title in [&movie.title, &movie.original_title] {
            let title_score = similarity(&normalized_query, title);
            if title_score > candidate.title_score {
                candidate.title_score = title_score;
                candidate.matched_title.clone_from(title);
            }
        }
        merge_candidate(&mut candidates, candidate);
    }
    for candidate in local {
        merge_candidate(&mut candidates, candidate);
    }
    Ok(candidates)
}

/// Adds a movie candidate or replaces the same ID when its title score is higher.
fn merge_candidate(candidates: &mut Vec<Candidate>, candidate: Candidate) {
    if let Some(existing) = candidates.iter_mut().find(|item| item.id == candidate.id) {
        if candidate.title_score > existing.title_score {
            *existing = candidate;
        }
    } else {
        candidates.push(candidate);
    }
}

/// Scores title similarity and the closest video's runtime against a TMDB movie.
///
/// `runtime` is in minutes, while video durations are in seconds. Returns the
/// overall score, runtime closeness, and selected video index. Closeness is the
/// shorter duration divided by the longer; the overall score weights title 80%
/// and runtime 20%. Missing or zero runtime, or no videos, gives no runtime
/// credit and returns `None` for both closeness and video index.
fn score(
    title_score: f64,
    runtime: Option<u32>,
    videos: &[Video],
) -> (f64, Option<f64>, Option<usize>) {
    let Some(runtime) = runtime.filter(|r| *r > 0) else {
        return (title_score * 0.8, None, None);
    };
    let closest = videos.iter().enumerate().min_by(|(_, a), (_, b)| {
        (a.seconds - f64::from(runtime) * 60.0)
            .abs()
            .total_cmp(&(b.seconds - f64::from(runtime) * 60.0).abs())
    });
    match closest {
        Some((index, video)) => {
            let movie_seconds = f64::from(runtime) * 60.0;
            let closeness = video.seconds.min(movie_seconds) / video.seconds.max(movie_seconds);
            (
                title_score * 0.8 + closeness * 0.2,
                Some(closeness),
                Some(index),
            )
        }
        None => (title_score * 0.8, None, None),
    }
}

/// Retrieves TMDB metadata and returns up to ten matches sorted by overall score.
///
/// Compares each candidate against its translated and alternative titles and
/// includes director and top-billed cast information.
pub fn details(
    client: &Client,
    token: &str,
    candidates: Vec<Candidate>,
    videos: &[Video],
    query: &str,
) -> Result<Vec<Match>> {
    details_from_base(
        client,
        "https://api.themoviedb.org",
        token,
        candidates,
        videos,
        query,
    )
}

/// Retrieves and ranks movie details from the given API base URL.
///
/// Missing movies are reported and skipped; other request or parsing failures
/// are returned. Returns an error if no candidate can be retrieved.
fn details_from_base(
    client: &Client,
    base: &str,
    token: &str,
    candidates: Vec<Candidate>,
    videos: &[Video],
    query: &str,
) -> Result<Vec<Match>> {
    let mut matches = Vec::new();
    let normalized_query = naming::normalize(query);
    for mut candidate in candidates {
        let response = client
            .get(format!("{base}/3/movie/{}", candidate.id))
            .query(&[(
                "append_to_response",
                "credits,alternative_titles,translations",
            )])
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
        for title in std::iter::once(&details.title)
            .chain(
                details
                    .alternative_titles
                    .titles
                    .iter()
                    .map(|item| &item.title),
            )
            .chain(
                details
                    .translations
                    .translations
                    .iter()
                    .map(|item| &item.data.title),
            )
        {
            let title_score = similarity(&normalized_query, title);
            if title_score > candidate.title_score {
                candidate.title_score = title_score;
                candidate.matched_title.clone_from(title);
            }
        }
        let (score, runtime_closeness, video_index) = score(candidate.title_score, runtime, videos);
        let directors = details
            .credits
            .crew
            .into_iter()
            .filter(|person| person.job == "Director" && !person.name.trim().is_empty())
            .map(|person| person.name)
            .collect();
        let mut cast = details.credits.cast;
        cast.sort_by_key(|person| person.order);
        let cast = cast
            .into_iter()
            .filter(|person| !person.name.trim().is_empty())
            .take(3)
            .map(|person| person.name)
            .collect();
        matches.push(Match {
            title: details.title,
            year,
            runtime,
            title_score: candidate.title_score,
            runtime_closeness,
            score,
            video_index,
            directors,
            cast,
            matched_title: candidate.matched_title,
        });
    }
    matches.sort_by(|a, b| b.score.total_cmp(&a.score));
    matches.truncate(MAX_CHOICES);
    if matches.is_empty() {
        bail!("None of the matching movies could be retrieved from TMDB");
    }
    Ok(matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks closest-video selection and missing-runtime scoring.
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
        let (exact, closeness, selected) = score(0.9, Some(120), &videos);
        assert_eq!(selected, Some(1));
        assert_eq!(closeness, Some(1.0));
        assert!((exact - 0.92).abs() < 1e-10);
        assert!(score(0.9, Some(90), &videos).0 < exact);
        assert_eq!(score(1.0, None, &videos), (0.8, None, None));
        assert_eq!(score(1.0, Some(0), &videos), (0.8, None, None));
        assert_eq!(score(1.0, Some(120), &[]), (0.8, None, None));
    }

    /// Checks symmetric runtime ratios and the title/runtime weighting.
    #[test]
    fn runtime_closeness_is_symmetric_and_weighted() {
        let videos = vec![Video {
            path: "one-hour.mkv".into(),
            seconds: 3600.0,
        }];
        for runtime in [30, 120] {
            let (overall, closeness, index) = score(0.75, Some(runtime), &videos);
            assert_eq!(closeness, Some(0.5));
            assert_eq!(index, Some(0));
            assert!((overall - 0.7).abs() < 1e-10);
        }
        let (_, closeness, _) = score(1.0, Some(60), &videos);
        assert_eq!(closeness, Some(1.0));
        let (_, closeness, _) = score(1.0, Some(240), &videos);
        assert_eq!(closeness, Some(0.25));
    }

    /// Checks that local export titles are ranked by fuzzy similarity.
    #[test]
    fn search_streams_export_and_ranks_title_similarity() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, r#"{{"id":1,"original_title":"Different"}}"#).unwrap();
        writeln!(file, r#"{{"id":2,"original_title":"The Matrix"}}"#).unwrap();
        let found = search(file.path(), "the matrix").unwrap();
        assert_eq!(found[0].id, 2);
        assert_eq!(found[0].title_score, 1.0);
    }

    /// Checks that malformed local export records produce an error.
    #[test]
    fn invalid_cache_is_reported() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, "bad json").unwrap();
        assert!(search(file.path(), "title").is_err());
    }

    /// Checks metadata, translated-title scoring, and ordered credits from the API.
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
            assert!(request.starts_with(
                "get /3/movie/42?append_to_response=credits%2calternative_titles%2ctranslations "
            ));
            assert!(request.contains("authorization: bearer test-token"));
            let body = r#"{"title":"Movie","release_date":"2001-02-03","runtime":120,"credits":{"cast":[{"name":"Third","order":2},{"name":"First","order":0},{"name":"Fourth","order":3},{"name":"Second","order":1}],"crew":[{"name":"Writer","job":"Writer"},{"name":"Director One","job":"Director"},{"name":"Director Two","job":"Director"}]},"alternative_titles":{"titles":[{"title":"Alternative Movie"}]},"translations":{"translations":[{"data":{"title":"The Beast"}}]}}"#;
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
                title_score: 0.1,
                matched_title: "Movie".to_owned(),
            }],
            &videos,
            "The Beast",
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(matches[0].year.as_deref(), Some("2001"));
        assert_eq!(matches[0].runtime, Some(120));
        assert_eq!(matches[0].video_index, Some(1));
        assert_eq!(matches[0].runtime_closeness, Some(1.0));
        assert_eq!(matches[0].score, 1.0);
        assert_eq!(matches[0].matched_title, "The Beast");
        assert_eq!(matches[0].directors, ["Director One", "Director Two"]);
        assert_eq!(matches[0].cast, ["First", "Second", "Third"]);
    }

    /// Checks that ranking precedes the ten-choice limit and empty credits are kept.
    #[test]
    fn limits_choices_after_sorting_and_handles_empty_credits() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for _ in 0..12 {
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
                let body = r#"{"title":"Movie","release_date":null,"runtime":null,"credits":{"cast":[],"crew":[]},"alternative_titles":{"titles":[]},"translations":{"translations":[]}}"#;
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        });
        let candidates = (0..12)
            .map(|id| Candidate {
                id,
                title_score: id as f64 / 12.0,
                matched_title: "unrelated".to_owned(),
            })
            .collect();
        let matches = details_from_base(
            &client().unwrap(),
            &base,
            "test-token",
            candidates,
            &[],
            "zzzz",
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(matches.len(), 10);
        assert!((matches[0].title_score - 11.0 / 12.0).abs() < 1e-10);
        assert!((matches[9].title_score - 2.0 / 12.0).abs() < 1e-10);
        assert!(matches[0].directors.is_empty());
        assert!(matches[0].cast.is_empty());
    }

    /// Checks that API and local search results merge by ID using the best title.
    #[test]
    fn api_search_merges_localized_results_with_local_candidates() {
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
            assert!(request.starts_with("get /3/search/movie?query=the+beast "));
            assert!(request.contains("authorization: bearer test-token"));
            let body = r#"{"results":[{"id":914206,"title":"The Beast","original_title":"La Bête"},{"id":7,"title":"Another","original_title":"Another"}]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });
        let candidates = search_api_from_base(
            &client().unwrap(),
            &base,
            "test-token",
            "The Beast",
            vec![
                Candidate {
                    id: 914206,
                    title_score: 0.1,
                    matched_title: "La Bête".to_owned(),
                },
                Candidate {
                    id: 8,
                    title_score: 0.9,
                    matched_title: "The Beasts".to_owned(),
                },
            ],
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(candidates.len(), 3);
        assert_eq!(candidates[0].id, 914206);
        assert_eq!(candidates[0].matched_title, "The Beast");
        assert_eq!(candidates[0].title_score, 1.0);
        assert!(candidates.iter().any(|candidate| candidate.id == 8));
    }

    /// Checks that a localized API match competes with local results by runtime.
    #[test]
    fn localized_beast_result_is_ranked_with_local_matches() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for _ in 0..22 {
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
                let request = String::from_utf8(request).unwrap();
                let body = if request.starts_with("GET /3/search/movie?") {
                    r#"{"results":[{"id":914206,"title":"The Beast","original_title":"La Bête"}]}"#
                } else if request.starts_with("GET /3/movie/914206?") {
                    r#"{"title":"The Beast","release_date":"2024-02-07","runtime":146,"credits":{"cast":[],"crew":[]},"alternative_titles":{"titles":[]},"translations":{"translations":[]}}"#
                } else {
                    r#"{"title":"The Beast","release_date":"2000-01-01","runtime":90,"credits":{"cast":[],"crew":[]},"alternative_titles":{"titles":[]},"translations":{"translations":[]}}"#
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        });
        let mut file = tempfile::NamedTempFile::new().unwrap();
        for id in 1..=20 {
            writeln!(file, r#"{{"id":{id},"original_title":"The Beast"}}"#).unwrap();
        }
        let client = client().unwrap();
        let local = search(file.path(), "The Beast").unwrap();
        let candidates =
            search_api_from_base(&client, &base, "test-token", "The Beast", local).unwrap();
        let videos = vec![Video {
            path: "feature.mkv".into(),
            seconds: 146.0 * 60.0,
        }];
        let matches = details_from_base(
            &client,
            &base,
            "test-token",
            candidates,
            &videos,
            "The Beast",
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(matches.len(), 10);
        assert_eq!(matches[0].title, "The Beast");
        assert_eq!(matches[0].year.as_deref(), Some("2024"));
        assert_eq!(matches[0].runtime, Some(146));
        assert_eq!(matches[0].title_score, 1.0);
        assert_eq!(matches[0].score, 1.0);
    }
}
