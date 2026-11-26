mod movies;
mod naming;
mod series;
mod tvdb;
mod video;

use anyhow::{Context, Result, bail};
use clap::Parser;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    version,
    about = "Match and rename a MakeMKV movie directory",
    after_help = "For TV episodes, use: makemkv-renamer series --help"
)]
struct Args {
    /// Directory containing the extracted videos
    directory: PathBuf,
    /// Override the default TMDB export cache directory
    #[arg(long)]
    cache_dir: Option<PathBuf>,
    /// Path to ffprobe (defaults to ffprobe on PATH)
    #[arg(long, default_value = "ffprobe")]
    ffprobe: PathBuf,
}

/// Prints a prompt and reads one trimmed line, failing on EOF or an I/O error.
fn prompt(message: &str) -> Result<String> {
    print!("{message}");
    io::stdout().flush()?;
    let mut input = String::new();
    if io::stdin().read_line(&mut input)? == 0 {
        bail!("Input ended; no changes were made");
    }
    Ok(input.trim().to_owned())
}

/// Asks for confirmation, accepting yes or no and defaulting to no.
fn yes(message: &str) -> Result<bool> {
    loop {
        match prompt(message)?.to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(true),
            "" | "n" | "no" => return Ok(false),
            _ => println!("Please enter y or n."),
        }
    }
}

/// Repeats a prompt until the user supplies a nonempty value.
fn required(message: &str) -> Result<String> {
    loop {
        let value = prompt(message)?;
        if !value.is_empty() {
            return Ok(value);
        }
        println!("A value is required.");
    }
}

/// Reads a number from 1 through `max` and returns its zero-based index.
fn choose_number(message: &str, max: usize) -> Result<usize> {
    loop {
        let input = prompt(message)?;
        if let Ok(number) = input.parse::<usize>()
            && (1..=max).contains(&number)
        {
            return Ok(number - 1);
        }
        println!("Enter a number from 1 to {max}.");
    }
}

/// Displays the available videos and returns the selected zero-based index.
fn choose_video(videos: &[video::Video]) -> Result<usize> {
    println!("Available videos:");
    for (index, video) in videos.iter().enumerate() {
        println!(
            "  {}. {} ({:.1} min)",
            index + 1,
            video.path.file_name().unwrap_or_default().to_string_lossy(),
            video.seconds / 60.0
        );
    }
    choose_number("Video number: ", videos.len())
}

/// Runs the interactive search, selection, and confirmed rename workflow.
///
/// Errors are propagated to the caller; declining the final confirmation leaves
/// the files unchanged.
fn run() -> Result<()> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "series")
    {
        return series::run();
    }
    let args = Args::parse();
    let directory = args
        .directory
        .canonicalize()
        .with_context(|| format!("Cannot access directory {}", args.directory.display()))?;
    if !directory.is_dir() {
        bail!("{} is not a directory", directory.display());
    }
    let directory_name = directory
        .file_name()
        .and_then(|s| s.to_str())
        .context("Directory name is not valid Unicode or has no parent")?;
    let (query, cuts) = naming::extract_query_and_cuts(directory_name)?;
    println!("Searching for: {query}");
    if !cuts.is_empty() {
        println!("Detected alternate cuts: {}", cuts.join(", "));
    }

    let videos = video::scan(&directory, &args.ffprobe)?;
    let cache_dir = match args.cache_dir {
        Some(path) => path,
        None => dirs::cache_dir()
            .context("Cannot determine a cache directory; use --cache-dir")?
            .join("makemkv-renamer"),
    };
    let client = movies::client()?;
    let cache = movies::ensure_cache(&client, &cache_dir)?;
    let token = std::env::var("TMDB_READ_ACCESS_TOKEN")
        .context("Set TMDB_READ_ACCESS_TOKEN to your TMDB API Read Access Token")?;
    if token.trim().is_empty() {
        bail!("TMDB_READ_ACCESS_TOKEN is empty");
    }
    let local = movies::search(&cache, &query)?;
    let candidates = movies::search_api(&client, &token, &query, local)?;
    if candidates.is_empty() {
        bail!("No movies found in the TMDB export or API search");
    }
    let matches = movies::details(&client, &token, candidates, &videos, &query)?;
    println!("\nTMDB matches (overall score: 80% title, 20% runtime closeness):");
    for (i, movie) in matches.iter().enumerate() {
        println!(
            "  {}. {} ({}) | overall score {:.1}% | title {:.1}% | runtime closeness {} | runtime {} | closest {}",
            i + 1,
            movie.title,
            movie.year.as_deref().unwrap_or("unknown year"),
            movie.score * 100.0,
            movie.title_score * 100.0,
            movie
                .runtime_closeness
                .map_or_else(|| "unknown".to_owned(), |score| format!("{score:.3}")),
            movie
                .runtime
                .map_or_else(|| "unknown".to_owned(), |r| format!("{r} min")),
            movie.video_index.map_or_else(
                || "unknown".to_owned(),
                |v| format!(
                    "{} ({:.1} min)",
                    videos[v]
                        .path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy(),
                    videos[v].seconds / 60.0
                )
            )
        );
        if movie.matched_title != movie.title {
            println!("     Matched title: {}", movie.matched_title);
        }
        println!(
            "     Director: {} | Cast: {}",
            if movie.directors.is_empty() {
                "unknown".to_owned()
            } else {
                movie.directors.join(", ")
            },
            if movie.cast.is_empty() {
                "unknown".to_owned()
            } else {
                movie.cast.join(", ")
            },
        );
    }
    println!("  0. Enter a title and year manually");
    let selected = loop {
        let input = prompt("Choose a movie number (or 0): ")?;
        if let Ok(number) = input.parse::<usize>()
            && number <= matches.len()
        {
            break number;
        }
        println!("Enter a number from 0 to {}.", matches.len());
    };

    let (title, year, video_index) = if selected == 0 {
        let title = required("Movie title: ")?;
        let year = read_year()?;
        let index = choose_video(&videos)?;
        (title, year, index)
    } else {
        let movie = &matches[selected - 1];
        let year = match &movie.year {
            Some(year) => year.clone(),
            None => {
                println!("TMDB has no release year for this movie.");
                read_year()?
            }
        };
        let index = match movie.video_index {
            Some(index) => index,
            None => {
                println!("TMDB has no runtime for this movie; choose a video.");
                choose_video(&videos)?
            }
        };
        (movie.title.clone(), year, index)
    };
    let safe_title = naming::safe_title(&title);
    if safe_title != title {
        println!("Filename-safe title: {safe_title}");
    }
    if safe_title.is_empty() {
        bail!("Movie title has no usable filename characters");
    }
    let basename = format!("{safe_title} ({year})");
    naming::validate_component(&basename)?;
    let cut = if yes("Add an alternate cut name to the video filename? [y/N] ")? {
        if !cuts.is_empty() {
            println!("Detected cuts:");
            for (index, cut) in cuts.iter().enumerate() {
                println!("  {}. {cut}", index + 1);
            }
            println!("  0. Enter another cut name");
            let choice = loop {
                let input = prompt("Cut number: ")?;
                if let Ok(number) = input.parse::<usize>()
                    && number <= cuts.len()
                {
                    break number;
                }
                println!("Enter a number from 0 to {}.", cuts.len());
            };
            if choice == 0 {
                required("Cut name: ")?
            } else {
                cuts[choice - 1].clone()
            }
        } else {
            required("Cut name: ")?
        }
    } else {
        String::new()
    };
    let video_basename = if cut.is_empty() {
        basename.clone()
    } else {
        format!("{basename} - {cut}")
    };
    naming::validate_component(&video_basename)?;
    let source_video = &videos[video_index].path;
    let extension = source_video.extension().context("Video has no extension")?;
    let mut video_name = std::ffi::OsString::from(video_basename);
    video_name.push(".");
    video_name.push(extension);
    let destination_video = directory.join(video_name);
    let destination_dir = directory
        .parent()
        .context("Directory has no parent")?
        .join(&basename);
    naming::check_destination(source_video, &destination_video)?;
    naming::check_destination(&directory, &destination_dir)?;
    println!(
        "\nDirectory: {} -> {}",
        directory.display(),
        destination_dir.display()
    );
    println!(
        "Video:     {} -> {}",
        source_video.display(),
        destination_dir
            .join(destination_video.file_name().unwrap_or_default())
            .display()
    );
    if !yes("Apply these changes? [y/N] ")? {
        println!("No changes made.");
        return Ok(());
    }
    rename(
        &directory,
        source_video,
        &destination_dir,
        &destination_video,
    )?;
    println!("Done.");
    Ok(())
}

/// Prompts until the user enters a valid four-digit release year.
fn read_year() -> Result<String> {
    loop {
        let year = required("Release year (YYYY): ")?;
        if naming::valid_year(&year) {
            return Ok(year);
        }
        println!("Enter a four-digit year (0001-9999).");
    }
}

/// Renames a video within its directory, then renames the directory.
///
/// `new_video` must be inside the original directory. Existing destinations
/// are rejected, and a failed directory rename triggers a video rename rollback.
fn rename(dir: &Path, video: &Path, new_dir: &Path, new_video: &Path) -> Result<()> {
    // Recheck immediately before the first move to avoid overwriting existing files.
    naming::check_destination(video, new_video)?;
    naming::check_destination(dir, new_dir)?;
    let video_changed = video != new_video;
    if video_changed {
        std::fs::rename(video, new_video).context("Failed to rename video")?;
    }
    if dir != new_dir
        && let Err(error) = std::fs::rename(dir, new_dir)
    {
        if video_changed {
            std::fs::rename(new_video, video).with_context(|| {
                format!(
                    "Directory rename failed ({error}); also failed to restore video {}",
                    video.display()
                )
            })?;
        }
        return Err(error).context("Failed to rename directory; video rename was rolled back");
    }
    Ok(())
}

/// Starts the CLI and reports an error with a nonzero exit status on failure.
fn main() {
    if let Err(error) = run() {
        eprintln!("Error: {error:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks that renaming leaves unrelated videos untouched.
    #[test]
    fn renames_selected_video_and_directory_without_changing_other_files() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("Original - Extended Cut");
        std::fs::create_dir(&dir).unwrap();
        let video = dir.join("title00.mkv");
        let other = dir.join("extra.mkv");
        std::fs::write(&video, "feature").unwrap();
        std::fs::write(&other, "extra").unwrap();
        let target_dir = parent.path().join("Movie (2001)");
        let target_video = dir.join("Movie (2001) - Extended Cut.mkv");
        rename(&dir, &video, &target_dir, &target_video).unwrap();
        assert_eq!(
            std::fs::read(target_dir.join("Movie (2001) - Extended Cut.mkv")).unwrap(),
            b"feature"
        );
        assert_eq!(
            std::fs::read(target_dir.join("extra.mkv")).unwrap(),
            b"extra"
        );
        assert!(!dir.exists());
    }

    /// Checks that an existing directory prevents any rename.
    #[test]
    fn refuses_collision_without_changing_original() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("Original");
        let target_dir = parent.path().join("Movie (2001)");
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(&target_dir).unwrap();
        let video = dir.join("title00.mkv");
        std::fs::write(&video, "feature").unwrap();
        assert!(rename(&dir, &video, &target_dir, &dir.join("Movie (2001).mkv")).is_err());
        assert_eq!(std::fs::read(video).unwrap(), b"feature");
    }
}
