use anyhow::{Result, bail};
use regex::Regex;
use std::path::Path;

/// Extracts recognized cut phrases and a movie search query from a directory name.
///
/// The query excludes recognized cuts and bracketed years from 1900 through
/// 2099. Returns an error if no searchable title remains.
pub fn extract_query_and_cuts(name: &str) -> Result<(String, Vec<String>)> {
    let pattern = Regex::new(
        r"(?i)\b(?:extended (?:cut|edition|version)|director['\u{2019}]?s (?:cut|edition)|theatrical (?:cut|edition|version)|unrated (?:cut|edition|version)|ultimate (?:cut|edition)|special edition|collector['\u{2019}]?s edition|final cut|remastered (?:cut|edition|version))\b",
    )?;
    let cuts = pattern
        .find_iter(name)
        .map(|m| m.as_str().to_owned())
        .collect();
    let without_cuts = pattern.replace_all(name, " ");
    let years = Regex::new(r"[\(\[]\s*(?:19|20)\d{2}\s*[\)\]]")?;
    let clean = years.replace_all(&without_cuts, " ");
    let query = clean.trim_matches(|c: char| c.is_whitespace() || "-_.()[]".contains(c));
    if normalize(query).is_empty() {
        bail!("Directory name contains no searchable movie title");
    }
    Ok((query.to_owned(), cuts))
}

/// Lowercases alphanumeric text and collapses other characters into spaces.
pub fn normalize(text: &str) -> String {
    let mut result = String::new();
    let mut space = true;
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            result.push(c);
            space = false;
        } else if !space {
            result.push(' ');
            space = true;
        }
    }
    result.trim_end().to_owned()
}

/// Returns whether `year` consists of four ASCII digits other than `0000`.
pub fn valid_year(year: &str) -> bool {
    year.len() == 4 && year.bytes().all(|c| c.is_ascii_digit()) && year != "0000"
}

/// Replaces or removes Windows-invalid title characters and trims whitespace.
///
/// This conversion may produce an empty string; callers must check the result.
pub fn safe_title(title: &str) -> String {
    let mut result = String::new();
    for c in title.chars() {
        match c {
            ':' => result.push_str(" -"),
            '/' | '\\' | '|' => result.push('-'),
            '<' | '>' | '"' | '?' | '*' => {}
            c if c.is_control() => result.push(' '),
            c => result.push(c),
        }
    }
    result.trim().to_owned()
}

/// Rejects empty, reserved, or Windows-invalid filename components.
pub fn validate_component(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
    {
        bail!(
            "Invalid filename component: {name:?}; choose a name without Windows-invalid characters"
        );
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    {
        bail!("Reserved Windows filename: {name:?}");
    }
    Ok(())
}

/// Rejects an existing destination unless it is the same path as the source.
///
/// Uses symlink metadata so that existing symlinks are also treated as collisions.
pub fn check_destination(source: &Path, destination: &Path) -> Result<()> {
    if source == destination {
        return Ok(());
    }
    match std::fs::symlink_metadata(destination) {
        Ok(_) => bail!("Destination already exists: {}", destination.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks cut and release-year removal during query extraction.
    #[test]
    fn removes_cuts_and_parenthesized_year() {
        let (query, cuts) = extract_query_and_cuts("Blade Runner (1982) - Director's Cut").unwrap();
        assert_eq!(query, "Blade Runner");
        assert_eq!(cuts, ["Director's Cut"]);
        assert_eq!(normalize("The.Matrix_2"), "the matrix 2");
    }

    /// Checks multiple cut phrases and curly apostrophes.
    #[test]
    fn detects_multiple_cuts_and_curly_apostrophe() {
        let (query, cuts) =
            extract_query_and_cuts("Film [Extended Edition] - Director’s Cut").unwrap();
        assert_eq!(query, "Film");
        assert_eq!(cuts.len(), 2);
    }

    /// Checks filename and year validation, including Windows reserved names.
    #[test]
    fn rejects_invalid_names_and_years() {
        assert!(validate_component("A: Movie (2000)").is_err());
        assert!(validate_component("CON").is_err());
        assert!(validate_component("A Movie (2000)").is_ok());
        assert!(!valid_year("0000"));
        assert!(!valid_year("20ab"));
        assert!(valid_year("2000"));
    }

    /// Checks replacement and removal of invalid Windows title characters.
    #[test]
    fn converts_windows_invalid_movie_title_characters() {
        assert_eq!(safe_title("Movie: Part 1/2?"), "Movie - Part 1-2");
    }

    /// Checks that an existing destination is rejected.
    #[test]
    fn refuses_existing_destination() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        std::fs::write(&source, "a").unwrap();
        std::fs::write(&destination, "b").unwrap();
        assert!(check_destination(&source, &destination).is_err());
        assert!(check_destination(&source, &source).is_ok());
    }
}
