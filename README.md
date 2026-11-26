# MakeMKV Renamer

An interactive CLI that matches a folder of MakeMKV video files to TMDB movies,
then renames the folder and the closest-runtime video. Other files are left alone.

## Requirements

- Rust and Cargo, to build the application.
- `ffprobe` from FFmpeg, available on `PATH` or passed via `--ffprobe`.
- A [TMDB API Read Access Token](https://www.themoviedb.org/settings/api).
  In PowerShell, set it for the current session:

  ```powershell
  $env:TMDB_READ_ACCESS_TOKEN = 'your-read-access-token'
  ```

  Do not commit the token. The token is sent only to TMDB in an authorization header.

## Usage

```powershell
cargo run --release -- "C:\Movies\Blade Runner - Director's Cut"
```

Use `--ffprobe "C:\path\to\ffprobe.exe"` if it is not on `PATH`, or
`--cache-dir "C:\path\to\cache"` to change the cache location. Run with
`--help` for all options. Only video files directly inside the directory are
considered; subdirectories and symbolic links are not traversed.

The first run asks permission to download TMDB's
[daily movie ID export](https://developer.themoviedb.org/docs/daily-id-exports).
The gzip is downloaded and decompressed into the system cache directory. An
existing export is refreshed only with permission when its modification time is
at least 30 days old. Declining a refresh keeps the old list; declining the
initial download stops the program. The program tries earlier dates if today's
export is not yet available. Downloads are validated before replacing the cache.

The directory name is searched after removing recognized cut names and a
parenthesized or bracketed year. The program combines the top 20 local original
title matches with the first page of TMDB movie search results, removing
duplicates by movie ID. It compares the query against original, translated and
alternative titles available for each candidate and uses the best title score.
The 10 highest-scoring matches are shown with their
directors and up to three top-billed cast members when available. They are
ranked by an overall score of 80% title similarity and 20% runtime closeness.
The closest video is chosen by absolute
runtime difference; its closeness is the shorter runtime divided by the longer,
from 0 to 1. An exact match scores 1, and a 60-minute video compared with a
30- or 120-minute movie scores 0.5. A missing runtime gets no runtime credit
and requires manual video selection. Runtimes of alternate cuts
may differ from TMDB's runtime, so check the suggested file before confirming.
Probe failures are reported and those files are excluded.
TMDB searches and metadata requests require network access; only the first
search results page is considered, so not every localized title will appear.

Choose a match or enter your own title and year. For a manually entered movie,
choose the video yourself. When requested, choose a detected cut or type one.
The program displays the proposed changes and asks for confirmation. It refuses
existing destinations rather than intentionally overwriting files. Movie titles
are converted to Windows-safe filenames (for example, `:` becomes ` -`);
invalid cut names are rejected. Video extensions are retained, for example:

```text
Blade Runner (1982)\
    Blade Runner (1982) - Director's Cut.mkv
```

Movie metadata is provided by TMDB. This product uses the TMDB API but is not
endorsed or certified by TMDB.

## TV series

The series workflow uses [TheTVDB API v4](https://thetvdb.github.io/v4-api/)
and requires your own API key. A subscriber-supported key also requires a
subscriber PIN; see [TheTVDB's API information](https://thetvdb.com/api-information).
In PowerShell, set the credentials for the current session:

```powershell
$env:TVDB_API_KEY = 'your-api-key'
$env:TVDB_PIN = 'your-subscriber-pin' # only for subscriber-supported keys
```

Do not commit credentials. Run the `series` command with one or more disc
directories under the same parent:

```powershell
cargo run --release -- series "C:\Video\Raised by Wolves Season 1 Disc 1" "C:\Video\Raised by Wolves Season 1 Disc 2" "C:\Video\Raised by Wolves Season 1 Disc 3"
```

Use `--ffprobe "C:\path\to\ffprobe.exe"` if needed. The program strips season
and disc numbers from the search title, shows TVDB series matches with available
writers and cast, and uses the selected series' official/aired episode order.
It asks for a season number if one is missing from a directory name. Disc
directories are ordered by season and disc number. If disc numbers are missing,
directory names determine order.

Review one disc at a time. For each disc the next unassigned episodes are
matched to its files to minimize total absolute runtime difference, ignoring
filename order. At most one episode per file is suggested. A missing match
costs 15 minutes, so files with very different runtimes can be left unmatched;
an unknown episode runtime costs five minutes for any file. This is a
heuristic: extras and incomplete discs can shift the suggested episode range.
Differences of at least five minutes are flagged, but review every assignment.
Each assignment shows the full video path.

Enter `episode video` to assign a file, `episode 0` to clear one, `play 3`
(or `play video 3`) to play video 3 with `mpv` on `PATH`, or `done` to confirm
that disc. Close mpv to return to the mapping prompt.
Numbers refer to the displayed lists; a file and an episode can each be assigned
only once. Assigning to another season requires confirmation. Use `back` to
revisit the prior disc; the current disc's mapping
will be reset and suggested again. TVDB sometimes lacks runtimes, titles, writers, or
cast; missing assigned episode titles are requested before output.

The final preview requires confirmation. Assigned videos are moved into
`Show Name (Year)\Season 01\Show Name (Year) - s01e01 - Episode Title.mkv`
beside the input directories. Existing output files are never intentionally
overwritten. Unassigned files and the original disc directories remain in
place. Moves use hard links followed by removal of source names, requiring a
filesystem that supports hard links. If a source removal fails, the command
reports the affected path and retains remaining sources and destination links;
inspect both locations before retrying.

Series metadata provided by [TheTVDB](https://thetvdb.com/).
