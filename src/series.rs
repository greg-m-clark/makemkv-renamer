use crate::{movies, naming, prompt, required, tvdb, video, yes};
use anyhow::{Context, Result, bail};
use clap::Parser;
use regex::Regex;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "makemkv-renamer series",
    about = "Organize extracted TV episodes"
)]
struct Args {
    /// Disc directories for the same series, under one parent directory
    #[arg(required = true, num_args = 1..)]
    directories: Vec<PathBuf>,
    /// Path to ffprobe (defaults to ffprobe on PATH)
    #[arg(long, default_value = "ffprobe")]
    ffprobe: PathBuf,
}

struct Disc {
    path: PathBuf,
    title: String,
    season: u32,
    disc: Option<u32>,
}

struct InputVideo {
    video: video::Video,
    season: u32,
    disc: Option<u32>,
}

struct Mapping {
    episode: tvdb::Episode,
    video: Option<usize>,
}

/// Extracts the search title and any season and disc numbers from a directory.
fn parse_directory(name: &str) -> Result<(String, Option<u32>, Option<u32>)> {
    let pattern = Regex::new(r"(?i)\b(season|disc|disk)\s*[-_. ]*\s*(\d+)\b")?;
    let mut season = None;
    let mut disc = None;
    for capture in pattern.captures_iter(name) {
        let value: u32 = capture[2]
            .parse()
            .context("Season or disc number is too large")?;
        let slot = if capture[1].eq_ignore_ascii_case("season") {
            &mut season
        } else {
            &mut disc
        };
        if slot.replace(value).is_some() {
            bail!("Multiple season or disc numbers in directory name: {name}");
        }
    }
    let cleaned = pattern.replace_all(name, " ");
    let (title, _) = naming::extract_query_and_cuts(&cleaned)?;
    Ok((title, season, disc))
}

/// Resolves inputs and preserves the season and disc associated with each directory.
fn read_discs(paths: Vec<PathBuf>) -> Result<Vec<Disc>> {
    let mut discs = Vec::new();
    let mut seen = HashSet::new();
    let mut parent = None;
    for path in paths {
        let path = path
            .canonicalize()
            .with_context(|| format!("Cannot access {}", path.display()))?;
        if !path.is_dir() {
            bail!("{} is not a directory", path.display());
        }
        if !seen.insert(path.clone()) {
            bail!("Directory supplied more than once: {}", path.display());
        }
        let directory_parent = path.parent().context("Directory has no parent")?;
        if let Some(expected) = &parent {
            if expected != directory_parent {
                bail!("All disc directories must share the same parent directory");
            }
        } else {
            parent = Some(directory_parent.to_owned());
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("Invalid directory name")?;
        let (title, season, disc) = parse_directory(name)?;
        let season = match season {
            Some(season) => season,
            None => loop {
                let input = required(&format!("Season number for {}: ", path.display()))?;
                match input.parse::<u32>() {
                    Ok(season) => break season,
                    Err(_) => println!("Enter a nonnegative season number."),
                }
            },
        };
        discs.push(Disc {
            path,
            title,
            season,
            disc,
        });
    }
    let first = naming::normalize(&discs[0].title);
    if discs
        .iter()
        .any(|disc| naming::normalize(&disc.title) != first)
    {
        println!("Warning: directory names produce different series titles.");
        for disc in &discs {
            println!("  {} -> {}", disc.path.display(), disc.title);
        }
        if !yes("Search using the first title anyway? [y/N] ")? {
            bail!("Series search cancelled");
        }
    }
    discs.sort_by(|a, b| {
        a.season
            .cmp(&b.season)
            .then(a.disc.cmp(&b.disc))
            .then(a.path.cmp(&b.path))
    });
    Ok(discs)
}

/// Compares filenames with digit runs in numeric order without parsing integers.
fn natural_cmp(a: &Path, b: &Path) -> Ordering {
    let a = a
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let b = b
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (start_i, start_j) = (i, j);
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let mut left = &a[start_i..i];
            let mut right = &b[start_j..j];
            while left.len() > 1 && left[0] == b'0' {
                left = &left[1..];
            }
            while right.len() > 1 && right[0] == b'0' {
                right = &right[1..];
            }
            let order = left.len().cmp(&right.len()).then_with(|| left.cmp(right));
            if order != Ordering::Equal {
                return order;
            }
        } else {
            let order = a[i].cmp(&b[j]);
            if order != Ordering::Equal {
                return order;
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j)).then_with(|| a.cmp(b))
}

/// Lists up to three named credits of the requested TVDB people type.
fn credits(series: &tvdb::Series, kind: &str) -> String {
    let mut people: Vec<_> = series
        .characters
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|person| {
            person
                .people_type
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains(kind))
        })
        .collect();
    people.sort_by_key(|person| person.sort.unwrap_or(i64::MAX));
    let mut names: Vec<(&str, usize)> = Vec::new();
    for person in people {
        if let Some(name) = person
            .person_name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
        {
            if let Some((_, count)) = names.iter_mut().find(|(existing, _)| *existing == name) {
                *count += 1;
            } else {
                names.push((name, 1));
            }
        }
    }
    if kind == "writ" {
        names.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    }
    if names.is_empty() {
        "unknown".to_owned()
    } else {
        names
            .into_iter()
            .take(3)
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Assigns the next episodes to distinct disc files with minimum total runtime error.
///
/// Dummy assignments cost 15 minutes, allowing very different files to be left
/// unmatched. An unknown episode runtime costs five minutes for any file.
fn suggest(episodes: &[tvdb::Episode], videos: &[&InputVideo]) -> Vec<Option<usize>> {
    let rows = episodes.len().min(videos.len());
    if rows == 0 {
        return vec![None; episodes.len()];
    }
    let columns = videos.len() + rows;
    let mut u = vec![0.0; rows + 1];
    let mut v = vec![0.0; columns + 1];
    let mut assigned = vec![0usize; columns + 1];
    let mut previous = vec![0usize; columns + 1];
    for row in 1..=rows {
        assigned[0] = row;
        let mut column = 0;
        let mut minimum = vec![f64::INFINITY; columns + 1];
        let mut used = vec![false; columns + 1];
        loop {
            used[column] = true;
            let current_row = assigned[column];
            let mut delta = f64::INFINITY;
            let mut next = 0;
            for candidate in 1..=columns {
                if used[candidate] {
                    continue;
                }
                let cost = if candidate <= videos.len() {
                    episodes[current_row - 1]
                        .runtime
                        .filter(|&r| r > 0)
                        .map_or(300.0, |runtime| {
                            (videos[candidate - 1].video.seconds - f64::from(runtime) * 60.0).abs()
                        })
                } else {
                    900.0
                };
                let reduced = cost - u[current_row] - v[candidate];
                if reduced < minimum[candidate] {
                    minimum[candidate] = reduced;
                    previous[candidate] = column;
                }
                if minimum[candidate] < delta {
                    delta = minimum[candidate];
                    next = candidate;
                }
            }
            for candidate in 0..=columns {
                if used[candidate] {
                    u[assigned[candidate]] += delta;
                    v[candidate] -= delta;
                } else {
                    minimum[candidate] -= delta;
                }
            }
            column = next;
            if assigned[column] == 0 {
                break;
            }
        }
        loop {
            let prior = previous[column];
            assigned[column] = assigned[prior];
            column = prior;
            if column == 0 {
                break;
            }
        }
    }
    let mut mapping = vec![None; episodes.len()];
    for (column, &row) in assigned.iter().enumerate().take(videos.len() + 1).skip(1) {
        if row != 0 {
            mapping[row - 1] = Some(column - 1);
        }
    }
    mapping
}

/// Formats an assigned video's full path and runtime comparison for the mapping.
fn format_assignment(mapping: &Mapping, videos: &[InputVideo], disc_indices: &[usize]) -> String {
    mapping.video.map_or_else(
        || "unassigned".to_owned(),
        |v| {
            let video = &videos[v].video;
            let number = disc_indices.iter().position(|&index| index == v);
            let label = number.map_or_else(|| "previous disc".to_owned(), |i| format!("video {}", i + 1));
            let duration = video.seconds / 60.0;
            match mapping.episode.runtime.filter(|r| *r > 0) {
                Some(runtime) => {
                    let difference = (duration - f64::from(runtime)).abs();
                    let warning = if difference >= 5.0 {
                        "; CHECK RUNTIME"
                    } else {
                        ""
                    };
                    format!(
                        "{label}: {} ({duration:.1} min; TVDB {runtime} min; difference {difference:.1} min{warning})",
                        video.path.display()
                    )
                }
                None => format!(
                    "{label}: {} ({duration:.1} min; TVDB runtime unknown)",
                    video.path.display()
                ),
            }
        },
    )
}

/// Suggests assignments for the next unassigned episodes on one disc.
fn suggest_disc(season: u32, indices: &[usize], mappings: &mut [Mapping], videos: &[InputVideo]) {
    let available: Vec<_> = mappings
        .iter()
        .enumerate()
        .filter(|(_, mapping)| mapping.episode.season == season && mapping.video.is_none())
        .map(|(index, _)| index)
        .collect();
    let episodes: Vec<_> = available
        .iter()
        .map(|&index| mappings[index].episode.clone())
        .collect();
    let disc_inputs: Vec<_> = indices.iter().map(|&index| &videos[index]).collect();
    for (episode_index, video) in available.into_iter().zip(suggest(&episodes, &disc_inputs)) {
        mappings[episode_index].video = video.map(|index| indices[index]);
    }
}

/// Clears only assignments belonging to the specified disc.
fn reset_disc(mappings: &mut [Mapping], indices: &[usize]) {
    for mapping in mappings {
        if mapping.video.is_some_and(|index| indices.contains(&index)) {
            mapping.video = None;
        }
    }
}

/// Reviews one disc's mappings; returns false to revisit the preceding disc.
fn edit_mappings(
    disc: &Disc,
    disc_indices: &[usize],
    mappings: &mut [Mapping],
    videos: &[InputVideo],
    can_go_back: bool,
) -> Result<bool> {
    edit_mappings_with(disc, disc_indices, mappings, videos, can_go_back, |path| {
        let status = std::process::Command::new("mpv")
            .arg("--")
            .arg(path)
            .status()
            .context("Could not start mpv; ensure it is on PATH")?;
        if !status.success() {
            bail!("mpv exited with {status}");
        }
        Ok(())
    })
}

/// Reviews one disc using the supplied video player.
fn edit_mappings_with(
    disc: &Disc,
    disc_indices: &[usize],
    mappings: &mut [Mapping],
    videos: &[InputVideo],
    can_go_back: bool,
    mut play: impl FnMut(&Path) -> Result<()>,
) -> Result<bool> {
    loop {
        println!("\nDisc: {}\nVideos:", disc.path.display());
        for (i, &index) in disc_indices.iter().enumerate() {
            let input = &videos[index];
            println!(
                "  {}. S{:02} disc {}: {} ({:.1} min)",
                i + 1,
                input.season,
                input.disc.map_or_else(|| "?".to_owned(), |d| d.to_string()),
                input.video.path.display(),
                input.video.seconds / 60.0
            );
        }
        println!("\nEpisodes:");
        for (i, mapping) in mappings.iter().enumerate() {
            let episode = &mapping.episode;
            println!(
                "  {}. s{:02}e{:02} {} -> {}",
                i + 1,
                episode.season,
                episode.number,
                episode
                    .name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("(title missing)"),
                format_assignment(mapping, videos, disc_indices)
            );
        }
        let input = prompt(
            "\nEnter 'episode video' to assign (0 clears), 'play <video number>', 'done', or 'back': ",
        )?;
        if input.eq_ignore_ascii_case("done") {
            if yes("Confirm this disc's mapping? [y/N] ")? {
                return Ok(true);
            }
            continue;
        }
        if input.eq_ignore_ascii_case("back") {
            if can_go_back {
                if yes("Revisit the previous disc? This disc's mapping will be reset. [y/N] ")? {
                    return Ok(false);
                }
            } else {
                println!("This is the first disc.");
            }
            continue;
        }
        let parts: Vec<_> = input.split_whitespace().collect();
        if parts
            .first()
            .is_some_and(|part| part.eq_ignore_ascii_case("play"))
        {
            let number = match parts.as_slice() {
                [_, number] => number.parse::<usize>().ok(),
                [_, label, number] if label.eq_ignore_ascii_case("video") => {
                    number.parse::<usize>().ok()
                }
                _ => None,
            };
            if let Some(number) = number
                && (1..=disc_indices.len()).contains(&number)
            {
                let path = &videos[disc_indices[number - 1]].video.path;
                println!("Opening {} in mpv. Close mpv to continue.", path.display());
                if let Err(error) = play(path) {
                    eprintln!("Cannot play {}: {error:#}", path.display());
                }
            } else {
                println!("Enter 'play <video number>', for example 'play 3'.");
            }
            continue;
        }
        let numbers: Vec<_> = input.split_whitespace().map(str::parse::<usize>).collect();
        if numbers.len() != 2 || numbers.iter().any(Result::is_err) {
            println!("Enter two numbers, for example '2 3', or 'done'.");
            continue;
        }
        let episode = numbers[0].as_ref().unwrap();
        let video = numbers[1].as_ref().unwrap();
        if *episode == 0 || *episode > mappings.len() || *video > disc_indices.len() {
            println!("Episode or video number is out of range.");
            continue;
        }
        let episode_index = episode - 1;
        if mappings[episode_index].episode.season != disc.season {
            println!("Warning: that episode is from a different season.");
            if !yes("Change its assignment anyway? [y/N] ")? {
                continue;
            }
        }
        if mappings[episode_index]
            .video
            .is_some_and(|v| !disc_indices.contains(&v))
        {
            println!("That episode is assigned on a previous disc; use 'back' to change it.");
            continue;
        }
        if *video == 0 {
            mappings[episode_index].video = None;
            continue;
        }
        let video_index = disc_indices[video - 1];
        if let Some(other) = mappings
            .iter()
            .position(|item| item.video == Some(video_index))
            && other != episode_index
        {
            println!(
                "Video is already assigned to episode {}; clear it first.",
                other + 1
            );
            continue;
        }
        mappings[episode_index].video = Some(video_index);
    }
}

/// Verifies an output directory is either absent or a real directory, not a symlink.
fn check_directory(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => Ok(()),
        Ok(_) => bail!(
            "Output directory is not a real directory: {}",
            path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Cannot inspect {}", path.display())),
    }
}

/// Builds the series folder name without repeating an existing matching year.
fn show_basename(title: &str, year: &str) -> Result<String> {
    let title = naming::safe_title(title);
    let suffix = format!(" ({year})");
    let title = title.strip_suffix(&suffix).unwrap_or(&title).trim_end();
    if title.is_empty() {
        bail!("Series title has no usable filename characters");
    }
    let show_name = format!("{title}{suffix}");
    naming::validate_component(&show_name)?;
    Ok(show_name)
}

/// Creates hard links without overwriting and then removes source names.
///
/// The common parent keeps moves on one filesystem. If link creation fails,
/// earlier links are removed; a source removal failure reports its exact path.
fn apply_moves(plan: &[(PathBuf, PathBuf)], show_dir: &Path) -> Result<()> {
    check_directory(show_dir)?;
    for (_, destination) in plan {
        let season_dir = destination.parent().context("Destination has no parent")?;
        check_directory(season_dir)?;
        naming::check_destination(Path::new(""), destination)?;
    }
    std::fs::create_dir_all(show_dir)
        .with_context(|| format!("Cannot create {}", show_dir.display()))?;
    let mut linked: Vec<&Path> = Vec::new();
    for (source, destination) in plan {
        let parent = destination.parent().context("Destination has no parent")?;
        let result = (|| -> Result<()> {
            check_directory(show_dir)?;
            check_directory(parent)?;
            std::fs::create_dir_all(parent)?;
            std::fs::hard_link(source, destination).with_context(|| {
                format!(
                    "Cannot link {} to {}",
                    source.display(),
                    destination.display()
                )
            })?;
            Ok(())
        })();
        if let Err(error) = result {
            for path in linked.iter().rev() {
                std::fs::remove_file(path).with_context(|| {
                    format!(
                        "{error:#}; also could not remove created link {}",
                        path.display()
                    )
                })?;
            }
            return Err(error);
        }
        linked.push(destination);
    }
    for (source, destination) in plan {
        std::fs::remove_file(source).with_context(|| format!(
            "Could not remove source {}; destination {} exists. Earlier files may have been moved; remaining source files and destination links are retained",
            source.display(), destination.display()
        ))?;
    }
    Ok(())
}

/// Runs series search, interactive episode mapping, and confirmed file moves.
pub fn run() -> Result<()> {
    let args = Args::parse_from(std::env::args_os().skip(1));
    let discs = read_discs(args.directories)?;
    let query = &discs[0].title;
    println!("Searching TVDB for: {query}");
    let key = std::env::var("TVDB_API_KEY").context("Set TVDB_API_KEY to your TVDB API key")?;
    if key.trim().is_empty() {
        bail!("TVDB_API_KEY is empty");
    }
    let pin = std::env::var("TVDB_PIN")
        .ok()
        .filter(|pin| !pin.trim().is_empty());
    let client = movies::client()?;
    let token = tvdb::login(&client, &key, pin.as_deref())?;
    let results = tvdb::search(&client, &token, query)?;
    if results.is_empty() {
        bail!("No matching series found on TVDB");
    }
    let mut choices = Vec::new();
    for result in results {
        let id: u64 = result
            .tvdb_id
            .parse()
            .context("Invalid TVDB series ID in search results")?;
        let info = tvdb::series(&client, &token, id)?;
        println!(
            "  {}. {} ({}) | writers: {} | cast: {}",
            choices.len() + 1,
            result.name.as_deref().unwrap_or(&info.name),
            result
                .year
                .as_deref()
                .or(info.year.as_deref())
                .unwrap_or("unknown year"),
            credits(&info, "writ"),
            credits(&info, "actor")
        );
        choices.push((id, info));
    }
    let selected = crate::choose_number("Choose a series number: ", choices.len())?;
    let (id, info) = &choices[selected];
    let year = info
        .year
        .as_deref()
        .filter(|year| naming::valid_year(year))
        .or_else(|| {
            info.first_aired
                .as_deref()
                .and_then(|date| date.get(..4))
                .filter(|year| naming::valid_year(year))
        })
        .map(str::to_owned)
        .map_or_else(crate::read_year, Ok)?;
    let show_name = show_basename(&info.name, &year)?;
    let parent = discs[0]
        .path
        .parent()
        .context("Input directory has no parent")?;
    let show_dir = parent.join(&show_name);
    let mut videos = Vec::new();
    let mut disc_videos = Vec::new();
    for disc in &discs {
        let start = videos.len();
        let mut scanned = video::scan(&disc.path, &args.ffprobe)?;
        scanned.sort_by(|a, b| natural_cmp(&a.path, &b.path));
        for video in scanned {
            videos.push(InputVideo {
                video,
                season: disc.season,
                disc: disc.disc,
            });
        }
        disc_videos.push((start..videos.len()).collect::<Vec<_>>());
    }
    let mut mappings = Vec::new();
    let seasons: BTreeSet<_> = discs.iter().map(|disc| disc.season).collect();
    for season in seasons {
        let episodes = tvdb::episodes(&client, &token, *id, season)?;
        mappings.extend(episodes.into_iter().map(|episode| Mapping {
            episode,
            video: None,
        }));
    }
    let mut disc_index = 0;
    let mut initialized = vec![false; discs.len()];
    while disc_index < discs.len() {
        let disc = &discs[disc_index];
        let indices = &disc_videos[disc_index];
        if !initialized[disc_index] {
            suggest_disc(disc.season, indices, &mut mappings, &videos);
            initialized[disc_index] = true;
        }
        if edit_mappings(disc, indices, &mut mappings, &videos, disc_index > 0)? {
            disc_index += 1;
        } else {
            reset_disc(&mut mappings, indices);
            initialized[disc_index] = false;
            disc_index -= 1;
        }
    }
    let mut plan = Vec::new();
    let mut destinations = HashSet::new();
    for mapping in &mappings {
        let Some(index) = mapping.video else {
            continue;
        };
        let episode = &mapping.episode;
        let episode_title = match episode.name.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(name) => name.to_owned(),
            None => required(&format!(
                "Title for s{:02}e{:02}: ",
                episode.season, episode.number
            ))?,
        };
        let episode_title = naming::safe_title(&episode_title);
        if episode_title.is_empty() {
            bail!("Episode title has no usable filename characters");
        }
        let filename = format!(
            "{show_name} - s{:02}e{:02} - {episode_title}",
            episode.season, episode.number
        );
        naming::validate_component(&filename)?;
        let source = &videos[index].video.path;
        let mut filename = std::ffi::OsString::from(filename);
        filename.push(".");
        filename.push(source.extension().context("Video has no extension")?);
        let destination = show_dir
            .join(format!("Season {:02}", episode.season))
            .join(filename);
        if !destinations.insert(destination.clone()) {
            bail!("Duplicate destination: {}", destination.display());
        }
        naming::check_destination(source, &destination)?;
        plan.push((source.clone(), destination));
    }
    if plan.is_empty() {
        bail!("No episodes are assigned; no changes made");
    }
    println!("\nProposed moves:");
    for (source, destination) in &plan {
        println!("  {} -> {}", source.display(), destination.display());
    }
    println!("Unassigned videos and input directories will be left in place.");
    if !yes("Apply these moves? [y/N] ")? {
        println!("No changes made.");
        return Ok(());
    }
    apply_moves(&plan, &show_dir)?;
    println!("Done.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks the example disc names retain season and disc metadata.
    #[test]
    fn parses_example_directories() {
        for disc in 1..=3 {
            let name = format!("Raised by Wolves Season 1 Disc {disc}");
            let (title, season, actual_disc) = parse_directory(&name).unwrap();
            assert_eq!(title, "Raised by Wolves");
            assert_eq!(season, Some(1));
            assert_eq!(actual_disc, Some(disc));
        }
        assert!(parse_directory("Show Season 1 Season 2").is_err());
    }

    /// Checks that a TVDB title containing its year is not given the year twice.
    #[test]
    fn avoids_duplicate_series_year() {
        assert_eq!(
            show_basename("Raised by Wolves (2020)", "2020").unwrap(),
            "Raised by Wolves (2020)"
        );
        assert_eq!(
            show_basename("Raised by Wolves", "2020").unwrap(),
            "Raised by Wolves (2020)"
        );
        assert!(show_basename("???", "2020").is_err());
    }

    /// Checks numeric filename ordering for both padded and unpadded track numbers.
    #[test]
    fn orders_tracks_numerically() {
        let mut names = ["track10.mkv", "track2.mkv", "track01.mkv"];
        names.sort_by(|a, b| natural_cmp(Path::new(a), Path::new(b)));
        assert_eq!(names, ["track01.mkv", "track2.mkv", "track10.mkv"]);
    }

    /// Checks runtime matching skips extras and does not depend on file order.
    #[test]
    fn suggests_ordered_episodes_and_skips_extra() {
        let episodes = vec![
            tvdb::Episode {
                season: 1,
                number: 1,
                name: Some("One".into()),
                runtime: Some(50),
            },
            tvdb::Episode {
                season: 1,
                number: 2,
                name: Some("Two".into()),
                runtime: Some(45),
            },
        ];
        let input: Vec<_> = [2700.0, 300.0, 3000.0]
            .iter()
            .map(|&seconds| InputVideo {
                video: video::Video {
                    path: "video.mkv".into(),
                    seconds,
                },
                season: 1,
                disc: Some(1),
            })
            .collect();
        let refs: Vec<_> = input.iter().collect();
        assert_eq!(suggest(&episodes, &refs), [Some(2), Some(0)]);
        assert_eq!(suggest(&episodes, &refs[2..]), [Some(0), None]);
    }

    /// Checks that episode assignments display the full video path and runtime.
    #[test]
    fn assignment_displays_full_video_path() {
        let path = PathBuf::from(r"C:\Video\Show Season 1 Disc 2\title03.mkv");
        let videos = vec![InputVideo {
            video: video::Video {
                path: path.clone(),
                seconds: 3000.0,
            },
            season: 1,
            disc: Some(2),
        }];
        let mut mapping = Mapping {
            episode: tvdb::Episode {
                season: 1,
                number: 1,
                name: Some("Pilot".into()),
                runtime: Some(56),
            },
            video: Some(0),
        };
        let shown = format_assignment(&mapping, &videos, &[0]);
        assert!(shown.contains(&path.display().to_string()));
        assert!(shown.contains("video 1"));
        assert!(shown.contains("CHECK RUNTIME"));
        mapping.episode.runtime = None;
        let shown = format_assignment(&mapping, &videos, &[0]);
        assert!(shown.contains(&path.display().to_string()));
        assert!(shown.contains("runtime unknown"));
        mapping.video = None;
        assert_eq!(format_assignment(&mapping, &videos, &[0]), "unassigned");
    }

    /// Checks disc two of the example uses the optimal unordered assignment.
    #[test]
    fn aligns_raised_by_wolves_example_in_disc_order() {
        let runtimes = [55, 56, 49];
        let durations = [55.2, 49.0, 54.9];
        let episodes: Vec<_> = runtimes
            .iter()
            .enumerate()
            .map(|(i, &runtime)| tvdb::Episode {
                season: 1,
                number: i as u32 + 1,
                name: None,
                runtime: Some(runtime),
            })
            .collect();
        let input: Vec<_> = durations
            .iter()
            .map(|&duration| InputVideo {
                video: video::Video {
                    path: "video.mkv".into(),
                    seconds: duration * 60.0,
                },
                season: 1,
                disc: None,
            })
            .collect();
        let refs: Vec<_> = input.iter().collect();
        assert_eq!(suggest(&episodes, &refs), [Some(2), Some(0), Some(1)]);
    }

    /// Checks matching optimizes the sum rather than greedily selecting one file.
    #[test]
    fn matching_minimizes_total_difference() {
        let episodes: Vec<_> = [50, 51]
            .iter()
            .enumerate()
            .map(|(i, &runtime)| tvdb::Episode {
                season: 1,
                number: i as u32 + 1,
                name: None,
                runtime: Some(runtime),
            })
            .collect();
        let input: Vec<_> = [50.5, 49.0]
            .iter()
            .map(|&duration| InputVideo {
                video: video::Video {
                    path: "video.mkv".into(),
                    seconds: duration * 60.0,
                },
                season: 1,
                disc: None,
            })
            .collect();
        let refs: Vec<_> = input.iter().collect();
        assert_eq!(suggest(&episodes, &refs), [Some(1), Some(0)]);
    }

    /// Checks disc progression preserves confirmed assignments and handles extras.
    #[test]
    fn disc_suggestions_respect_confirmed_and_reset_only_current_disc() {
        let mut mappings: Vec<_> = [40, 50, 60]
            .iter()
            .enumerate()
            .map(|(i, &runtime)| Mapping {
                episode: tvdb::Episode {
                    season: 1,
                    number: i as u32 + 1,
                    name: None,
                    runtime: Some(runtime),
                },
                video: None,
            })
            .collect();
        let videos: Vec<_> = [40.0, 3.0, 60.0, 50.0]
            .iter()
            .map(|&duration| InputVideo {
                video: video::Video {
                    path: "video.mkv".into(),
                    seconds: duration * 60.0,
                },
                season: 1,
                disc: None,
            })
            .collect();
        suggest_disc(1, &[0, 1], &mut mappings, &videos);
        assert_eq!(
            mappings.iter().map(|m| m.video).collect::<Vec<_>>(),
            [Some(0), None, None]
        );
        suggest_disc(1, &[2, 3], &mut mappings, &videos);
        assert_eq!(
            mappings.iter().map(|m| m.video).collect::<Vec<_>>(),
            [Some(0), Some(3), Some(2)]
        );
        reset_disc(&mut mappings, &[2, 3]);
        assert_eq!(
            mappings.iter().map(|m| m.video).collect::<Vec<_>>(),
            [Some(0), None, None]
        );
    }

    /// Checks missing runtimes and large mismatches retain usable alternatives.
    #[test]
    fn missing_runtime_and_large_mismatch_are_handled() {
        let episodes = vec![
            tvdb::Episode {
                season: 1,
                number: 1,
                name: None,
                runtime: None,
            },
            tvdb::Episode {
                season: 1,
                number: 2,
                name: None,
                runtime: Some(50),
            },
        ];
        let videos: Vec<_> = [50.0, 2.0]
            .iter()
            .map(|&duration| InputVideo {
                video: video::Video {
                    path: "video.mkv".into(),
                    seconds: duration * 60.0,
                },
                season: 1,
                disc: None,
            })
            .collect();
        let refs: Vec<_> = videos.iter().collect();
        assert_eq!(suggest(&episodes, &refs), [Some(1), Some(0)]);
        let refs: Vec<_> = videos[1..].iter().collect();
        assert_eq!(suggest(&episodes[1..], &refs), [None]);
    }

    /// Provides a subprocess harness for the interactive disc reviewer.
    #[test]
    fn interactive_disc_harness() {
        if std::env::var_os("MAKEMKV_DISC_TEST").is_none() {
            return;
        }
        let disc = Disc {
            path: "Disc 1".into(),
            title: "Show".into(),
            season: 1,
            disc: Some(1),
        };
        let videos: Vec<_> = [40.0, 50.0]
            .iter()
            .map(|&duration| InputVideo {
                video: video::Video {
                    path: format!("track{duration}.mkv").into(),
                    seconds: duration * 60.0,
                },
                season: 1,
                disc: Some(1),
            })
            .collect();
        let mut mappings: Vec<_> = [40, 50]
            .iter()
            .enumerate()
            .map(|(i, &runtime)| Mapping {
                episode: tvdb::Episode {
                    season: 1,
                    number: i as u32 + 1,
                    name: None,
                    runtime: Some(runtime),
                },
                video: Some(i),
            })
            .collect();
        let mut played = Vec::new();
        assert!(
            edit_mappings_with(&disc, &[0, 1], &mut mappings, &videos, false, |path| {
                played.push(path.to_owned());
                Ok(())
            })
            .unwrap()
        );
        assert_eq!(
            played,
            [PathBuf::from("track50.mkv"), PathBuf::from("track40.mkv")]
        );
        assert_eq!(
            mappings.iter().map(|m| m.video).collect::<Vec<_>>(),
            [Some(1), Some(0)]
        );
        assert!(!edit_mappings(&disc, &[0, 1], &mut mappings, &videos, true).unwrap());
    }

    /// Exercises clearing, reassignment, disc confirmation, and back navigation.
    #[test]
    fn interactive_disc_review() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "series::tests::interactive_disc_harness",
                "--nocapture",
            ])
            .env("MAKEMKV_DISC_TEST", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(
                b"play video 2\nplay 1\nplay video 9\n1 0\n2 0\n1 2\n2 1\ndone\ny\nback\ny\n",
            )
            .unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = String::from_utf8(output.stdout).unwrap();
        assert!(output.contains("Disc: Disc 1"));
        assert!(output.contains("track50.mkv"));
        assert!(output.contains("Enter 'play <video number>', for example 'play 3'."));
        assert!(output.contains("Confirm this disc's mapping?"));
    }

    /// Checks ranked writers, cast billing order, and missing series credits.
    #[test]
    fn displays_available_series_credits() {
        let show: tvdb::Series = serde_json::from_str(
            r#"{"name":"Show","year":"2020","characters":[
                {"personName":"Writer B","peopleType":"Writer","sort":2},
                {"personName":"Writer A","peopleType":"Writer","sort":1},
                {"personName":"Writer B","peopleType":"Writer","sort":3},
                {"personName":"Actor B","peopleType":"Actor","sort":1},
                {"personName":"Actor A","peopleType":"Actor","sort":0}
            ]}"#,
        )
        .unwrap();
        assert_eq!(credits(&show, "writ"), "Writer B, Writer A");
        assert_eq!(credits(&show, "actor"), "Actor A, Actor B");
        assert_eq!(credits(&show, "director"), "unknown");
    }

    /// Checks that validated moves preserve extra files and refuse existing targets.
    #[test]
    fn moves_selected_files_without_overwriting() {
        let root = tempfile::tempdir().unwrap();
        let disc = root.path().join("disc");
        std::fs::create_dir(&disc).unwrap();
        let source = disc.join("episode.mkv");
        let extra = disc.join("extra.mkv");
        std::fs::write(&source, b"episode").unwrap();
        std::fs::write(&extra, b"extra").unwrap();
        let show = root.path().join("Show (2020)");
        let destination = show
            .join("Season 01")
            .join("Show (2020) - s01e01 - Pilot.mkv");
        apply_moves(&[(source.clone(), destination.clone())], &show).unwrap();
        assert!(!source.exists());
        assert_eq!(std::fs::read(&destination).unwrap(), b"episode");
        assert_eq!(std::fs::read(&extra).unwrap(), b"extra");
        std::fs::write(&source, b"other").unwrap();
        assert!(apply_moves(&[(source.clone(), destination.clone())], &show).is_err());
        assert_eq!(std::fs::read(&source).unwrap(), b"other");
        assert_eq!(std::fs::read(&destination).unwrap(), b"episode");
    }

    /// Checks a failed link rolls back links created for earlier files.
    #[test]
    fn link_failure_preserves_all_originals() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.mkv");
        std::fs::write(&source, b"video").unwrap();
        let show = root.path().join("Show (2020)");
        let first = show.join("Season 01").join("first.mkv");
        let second = show.join("Season 01").join("second.mkv");
        let missing = root.path().join("missing.mkv");
        assert!(apply_moves(&[(source.clone(), first.clone()), (missing, second)], &show).is_err());
        assert!(source.exists());
        assert!(!first.exists());
    }
}
