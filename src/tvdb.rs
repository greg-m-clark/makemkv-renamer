use anyhow::{Context, Result, bail};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const BASE: &str = "https://api4.thetvdb.com/v4";

#[derive(Deserialize)]
struct Response<T> {
    data: T,
    links: Option<Links>,
}

#[derive(Deserialize)]
struct Links {
    next: Option<String>,
}

#[derive(Serialize)]
struct Login<'a> {
    apikey: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pin: Option<&'a str>,
}

#[derive(Deserialize)]
struct Token {
    token: String,
}

#[derive(Debug, Deserialize)]
pub struct SearchResult {
    pub tvdb_id: String,
    pub name: Option<String>,
    pub year: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Series {
    pub name: String,
    pub year: Option<String>,
    #[serde(rename = "firstAired")]
    pub first_aired: Option<String>,
    pub characters: Option<Vec<Character>>,
}

#[derive(Debug, Deserialize)]
pub struct Character {
    #[serde(rename = "personName")]
    pub person_name: Option<String>,
    #[serde(rename = "peopleType")]
    pub people_type: Option<String>,
    pub sort: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Episode {
    #[serde(rename = "seasonNumber")]
    pub season: u32,
    pub number: u32,
    pub name: Option<String>,
    pub runtime: Option<u32>,
}

#[derive(Deserialize)]
struct Episodes {
    episodes: Vec<Episode>,
}

/// Authenticates with the user's TVDB API key and optional subscriber PIN.
pub fn login(client: &Client, key: &str, pin: Option<&str>) -> Result<String> {
    login_at(client, BASE, key, pin)
}

/// Authenticates against the supplied TVDB API base.
fn login_at(client: &Client, base: &str, key: &str, pin: Option<&str>) -> Result<String> {
    let response: Response<Token> = client
        .post(format!("{base}/login"))
        .json(&Login { apikey: key, pin })
        .send()
        .context("TVDB login request failed")?
        .error_for_status()
        .context("TVDB login failed; check the API key and subscriber PIN")?
        .json()
        .context("Invalid TVDB login response")?;
    if response.data.token.trim().is_empty() {
        bail!("TVDB returned an empty authentication token");
    }
    Ok(response.data.token)
}

/// Searches TVDB for series, including aliases and translated titles.
pub fn search(client: &Client, token: &str, query: &str) -> Result<Vec<SearchResult>> {
    search_at(client, BASE, token, query)
}

/// Searches for series against the supplied TVDB API base.
fn search_at(client: &Client, base: &str, token: &str, query: &str) -> Result<Vec<SearchResult>> {
    let response: Response<Vec<SearchResult>> = client
        .get(format!("{base}/search"))
        .query(&[("query", query), ("type", "series"), ("limit", "10")])
        .bearer_auth(token)
        .send()
        .context("TVDB series search failed")?
        .error_for_status()
        .context("TVDB series search failed")?
        .json()
        .context("Invalid TVDB search response")?;
    Ok(response.data)
}

/// Retrieves a series and its available series-level credits.
pub fn series(client: &Client, token: &str, id: u64) -> Result<Series> {
    series_at(client, BASE, token, id)
}

/// Retrieves series details from the supplied TVDB API base.
fn series_at(client: &Client, base: &str, token: &str, id: u64) -> Result<Series> {
    let response: Response<Series> = client
        .get(format!("{base}/series/{id}/extended"))
        .bearer_auth(token)
        .send()
        .with_context(|| format!("TVDB series {id} request failed"))?
        .error_for_status()
        .with_context(|| format!("TVDB series {id} request failed"))?
        .json()
        .with_context(|| format!("Invalid TVDB series {id} response"))?;
    Ok(response.data)
}

/// Retrieves all official-order episodes for a season, following pagination.
pub fn episodes(client: &Client, token: &str, id: u64, season: u32) -> Result<Vec<Episode>> {
    episodes_at(client, BASE, token, id, season)
}

/// Retrieves the official-order season from the supplied TVDB API base.
fn episodes_at(
    client: &Client,
    base: &str,
    token: &str,
    id: u64,
    season: u32,
) -> Result<Vec<Episode>> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    let mut page = 0u32;
    loop {
        let response: Response<Episodes> = client
            .get(format!("{base}/series/{id}/episodes/official"))
            .query(&[("season", season), ("page", page)])
            .bearer_auth(token)
            .send()
            .with_context(|| format!("TVDB season {season} page {page} request failed"))?
            .error_for_status()
            .with_context(|| format!("TVDB season {season} page {page} request failed"))?
            .json()
            .with_context(|| format!("Invalid TVDB season {season} page {page} response"))?;
        result.extend(
            response
                .data
                .episodes
                .into_iter()
                .filter(|e| e.season == season),
        );
        let next = response.links.and_then(|links| links.next);
        let Some(next) = next.filter(|s| !s.is_empty()) else {
            break;
        };
        if !seen.insert(next) || page >= 999 {
            bail!("Invalid or repeated TVDB pagination for season {season}");
        }
        page += 1;
    }
    result.sort_by_key(|episode| episode.number);
    if result.is_empty() {
        bail!("TVDB returned no official-order episodes for season {season}");
    }
    if result
        .windows(2)
        .any(|pair| pair[0].number == pair[1].number)
    {
        bail!("TVDB returned duplicate episode numbers for season {season}");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Exercises login, series search, credits, and official episode pagination.
    #[test]
    fn tvdb_requests_and_paginated_episodes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for index in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0; 1024];
                let header_end = loop {
                    let count = stream.read(&mut buffer).unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&buffer[..count]);
                    if let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let headers = String::from_utf8_lossy(&bytes[..header_end]).to_ascii_lowercase();
                let content_length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .and_then(|length| length.parse::<usize>().ok())
                    .unwrap_or(0);
                while bytes.len() < header_end + content_length {
                    let count = stream.read(&mut buffer).unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&buffer[..count]);
                }
                let body = match index {
                    0 => {
                        assert!(headers.starts_with("post /login "));
                        let request: serde_json::Value =
                            serde_json::from_slice(&bytes[header_end..]).unwrap();
                        assert_eq!(request["apikey"], "key");
                        assert!(request.get("pin").is_none());
                        r#"{"status":"success","data":{"token":"token"}}"#
                    }
                    1 => {
                        assert!(headers.starts_with(
                            "get /search?query=raised+by+wolves&type=series&limit=10 "
                        ));
                        assert!(headers.contains("authorization: bearer token"));
                        r#"{"data":[{"tvdb_id":"123","name":"Raised by Wolves","year":"2020"}]}"#
                    }
                    2 => {
                        assert!(headers.starts_with("get /series/123/extended "));
                        r#"{"data":{"name":"Raised by Wolves","year":"2020","firstAired":"2020-09-03","characters":[{"personName":"A Writer","peopleType":"Writer","sort":0},{"personName":"An Actor","peopleType":"Actor","sort":0}]}}"#
                    }
                    3 => {
                        assert!(
                            headers
                                .starts_with("get /series/123/episodes/official?season=1&page=0 ")
                        );
                        r#"{"data":{"episodes":[{"seasonNumber":1,"number":2,"name":"Two","runtime":48}]},"links":{"next":"?page=1"}}"#
                    }
                    _ => {
                        assert!(
                            headers
                                .starts_with("get /series/123/episodes/official?season=1&page=1 ")
                        );
                        r#"{"data":{"episodes":[{"seasonNumber":1,"number":1,"name":"One","runtime":53}]},"links":{"next":null}}"#
                    }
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
        let client = crate::movies::client().unwrap();
        let token = login_at(&client, &base, "key", None).unwrap();
        let results = search_at(&client, &base, &token, "Raised by Wolves").unwrap();
        assert_eq!(results[0].tvdb_id, "123");
        let info = series_at(&client, &base, &token, 123).unwrap();
        assert_eq!(info.characters.unwrap().len(), 2);
        let episodes = episodes_at(&client, &base, &token, 123, 1).unwrap();
        assert_eq!(
            episodes.iter().map(|e| e.number).collect::<Vec<_>>(),
            [1, 2]
        );
        server.join().unwrap();
    }
}
