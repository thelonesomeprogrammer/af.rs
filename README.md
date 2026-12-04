# af.rs: automatic file rename service

`afrs` is a headless, low-footprint replacement for FileBot that is open source forever under GPL-3.0. It runs as a Docker container. It watches your download folders and sorts every finished download into a clean library by **hardlinking**, moving, copying or symlinking it under a canonical name.

- **TV episodes:** `S01E02`, `1x02`, multi-episode files, air dates, anime absolute numbers, and season folders and packs. With a TMDB key, it adds canonical show names and episode titles.
- **Movies:** title, year, editions and `cd1`/`part 2` files. With a TMDB key, it adds canonical titles.
- **Ebooks:** title, author, series and ISBN come from the EPUB's own metadata or the file name, and are canonicalized through [rreading-glasses](https://github.com/blampe/rreading-glasses) (no key needed).
- **Audiobooks:** metadata comes from the audio tags (ID3, M4B and more) and the `Author/Series/01 - Title` folder layout. A multi-file book, including `CD1/CD2` folders, moves as **one unit** and keeps its file names. Several `.m4b` files in one folder are separate books, unless they are numbered parts of one (`001 - Oathbringer.m4b`, `002 - Oathbringer.m4b`, … or the same album tag). MP3 releases are handled too: per-disc albums (`Title (Disc 01)`), `(Unabridged)`, bitrates and `Narrated by …` credits are cleaned up, and in `auto` mode they are told apart from music (see [Kinds](#kinds)).
- **Books in parts:** `Title (Part 1 of 2)`, `Title - Pt 2`, `Title, Part Two` and `Title (1 of 2)` in names or tags set `part` and `parts`. The title is looked up without the marker, and every part lands in the same book folder (`Sunrise on the Reaping/Part 1/`, `Part 2/`).
- **Generic files:** you write a regex and a naming template.
- **Subtitles and extras:** `.srt` files (with their `.en`/`.forced` tags), release `Subs/` folders, `.nfo` files and posters follow their main file.
- **Safe:** nothing is touched until a download has settled. Writes are atomic (temp file plus rename). A journal remembers every operation, so files are never processed twice and `afrs undo` (or the History page) reverts whole batches.
- **Small:** one static binary of about 11 MB (SQLite included) in a `scratch` image, using about 16 MB of RAM. An optional [review UI](#review-ui) is there for the rare file it cannot identify by itself.

## Quick start

```yaml
# docker-compose.yml (see docker-compose.example.yml)
services:
  afrs:
    image: ghcr.io/thelonesomeprogrammer/af.rs:latest
    restart: unless-stopped
    user: "1000:1000"           # owner of your media files
    environment:
      AF_INPUT: /data/downloads/complete
      AF_OUTPUT: /data/media
      AF_KIND: auto             # tv, movies, ebooks and audiobooks
      # AF_TMDB_API_KEY: "..."  # optional
    volumes:
      - ./config:/config        # afrs.db: undo history, review queue, caches
      - /srv/data:/data         # ONE mount holding downloads AND media
```

> **Hardlinks only work within one filesystem.** Mount a single folder that contains both your downloads and your library (for example `/srv/data:/data`), not two separate volumes. If source and destination are on different filesystems, `afrs` copies instead (`fallback_copy = true`) or reports an error (`fallback_copy = false`).

Before you let it loose, do a dry run:

```bash
docker compose run --rm afrs run --action test
```

## How it works

1. Each top-level entry in a watched folder is one unit: a single file, or a release folder holding a season pack or an audiobook. `afrs` notices new units through inotify, and with a periodic rescan as a fallback on NFS/SMB.
2. A unit is processed only after its file count, size and modification time have stayed the same for `settle_secs`, and when it holds no partial-download files (`.part`, `.!qB`, `.crdownload`, ...).
3. Each file is identified from its name, its parent folders inside the input, and its embedded tags. Online metadata is optional and conservative: an unclear match keeps the parsed name.
4. The destination is rendered from the naming format. The file is hardlinked, moved, copied or symlinked, and its sidecars follow it.
5. Every operation is recorded in the journal, in the database at `/config/afrs.db`.

### State and caching

Everything `afrs` must remember across restarts lives in one [SQLite](https://sqlite.org) database file, `/config/afrs.db` (compiled into the binary, nothing to run next to it):

- the **journal** (undo history, and the "already processed" check);
- the **review queue** and dismissed files;
- the **metadata cache** (provider responses, for `cache_ttl_hours`; expired entries are pruned at start);
- the **audiobook scan cache**: whether an mp3 folder is a book or music needs its tags and play times, so the answer is kept until the files change. A restart no longer re-reads every music folder.

Every change is a transaction, so a crash never leaves half an operation behind. The database runs in WAL mode: `afrs undo`, `afrs run` and `afrs import` work while the daemon is running (so does the web UI's **History** page). By default (`AF_DB_SYNC` unset) a commit survives a crash of `afrs`, and a power cut can lose only the last few; `AF_DB_SYNC=every` flushes every commit to disk, which makes bulk placement several times slower.

Upgrading from a version that used `journal.jsonl`, `review.json` and `cache/`: they are imported into the new database on first start and renamed to `*.imported`.

### Performance

Medians of three runs on one 4-core machine, release builds: the last version with JSON files and tiny_http vs this one.

| | JSON files + tiny_http | SQLite + axum |
| --- | --- | --- |
| Place 2 000 files (`afrs run`) | 0.07 s | 0.17 s |
| `afrs run` with nothing new (2 000 placed files) | 0.02 s | 0.02 s |
| Start with a 20 000-entry journal | 0.03 s | 0.04 s |
| One-time import of a 20 000-entry `journal.jsonl` | | 0.24 s |
| Review UI, 1 client | 23 req/s, ~44 ms each | 3 200–5 100 req/s, under 0.5 ms each |
| Review UI, 32 clients | 180–680 req/s | 9 900–15 400 req/s |
| Restart with music in the inputs | re-reads every music folder's tags | answered from the scan cache |
| Binary / RSS after a web load test | 6.4 MB / 9 MB | 11 MB / 16 MB |

The old web server stalled about 40 ms on every request; axum answers in well under a millisecond. Placing files costs a little more than appending to a JSON file, in exchange for transactional writes and caches that survive restarts. (An embedded SurrealDB was tried first: it was no faster than SQLite on any of these, while making the binary 59 MB, using 50–85 MB of RAM, taking 0.2 s to open and locking out the CLI while the daemon ran.)

The review UI stays responsive while the daemon works through a backlog: the journal and the review queue are locked only for the in-memory check or the database write, never while files are read, metadata is looked up online or links are made.

## Configuration

`afrs` reads `/config/af.toml`, or the file named by `AF_CONFIG` or `--config`. [`examples/af.toml`](examples/af.toml) lists every option with its default. Environment variables override the file. Run `afrs check-config` to validate a config; it lists every problem it finds.

```toml
[general]
settle_secs = 30
scan_interval_secs = 300   # 0 = off
inotify = true             # false on network shares; rely on scanning
action = "hardlink"        # hardlink | move | copy | symlink | test
conflict = "skip"          # skip | overwrite | rename_suffix | replace_if_larger

[metadata]
tmdb_api_key = ""          # TMDB v3 key or v4 read token; empty = offline
books_url = "https://api.bookinfo.pro"
audible_region = "us"      # audiobooks: us | uk | de | fr | ca | au | it | es | in | jp; "" = off

[[watch]]
input = "/data/downloads/tv"
output = "/data/media/tv"
kind = "tv"                # auto | tv | movie | ebook | audiobook | generic
# match = '...'            # only files whose name matches (captures become {1}, {2}, ...)
# format = "..."           # naming format, defaults below
# action / conflict        # per-watch overrides
```

| Environment variable | Overrides |
| --- | --- |
| `AF_CONFIG` | path of the config file |
| `AF_SETTLE_SECS`, `AF_SCAN_INTERVAL_SECS`, `AF_INOTIFY` | `general.*` |
| `AF_ACTION`, `AF_CONFLICT`, `AF_FALLBACK_COPY` | `general.*` |
| `AF_DATABASE` | `general.database` (default: `afrs.db` next to the journal) |
| `AF_DB_SYNC` | `every`: flush every database commit to disk (default: let SQLite's WAL batch them) |
| `AF_JOURNAL`, `AF_CACHE_DIR` | `general.*` (legacy files, imported once) |
| `AF_TMDB_API_KEY`, `AF_TMDB_URL`, `AF_LANGUAGE`, `AF_BOOKS_URL`, `AF_AUDIBLE_REGION`, `AF_CACHE_TTL_HOURS` | `metadata.*` |
| `AF_INPUT` + `AF_OUTPUT` (+ `AF_KIND`, `AF_MATCH`, `AF_FORMAT`) | adds one watch folder |
| `AF_UNCERTAIN`, `AF_REVIEW_FILE` | `general.uncertain`, `general.review_file` |
| `AF_WEB_LISTEN`, `AF_WEB_PASSWORD` | `web.listen`, `web.password` |
| `AF_LOG` | log filter, e.g. `afrs=debug` |

### Kinds

| `kind` | Handles |
| --- | --- |
| `auto` | Videos (TV if a season/episode is found, otherwise movie), ebooks and audiobooks. `.m4b`/`.aax` files are always books; MP3 and other audio only when the release looks like an audiobook rather than music (below) |
| `tv`, `movie` | Video files only |
| `ebook` | `.epub` `.mobi` `.azw3` `.pdf` `.cbz` ... |
| `audiobook` | Any audio. A folder of chapters, including `CD1/CD2`, is one book |
| `generic` | Every file, or those matching `match`. Default format `{original_name}` |

In `auto` mode, a folder of MP3s (or a lone MP3) is an audiobook when any of these hold, and music is left alone otherwise:

- its name says so: `audiobook`, `unabridged`, `abridged`, `narrated by`, `read by`, `Hörbuch`, or an Audible ASIN;
- the genre tag is `Audiobook`, `Spoken Word` or `Speech`;
- most files are named like chapters (`Chapter 01.mp3`, `Kapitel 3.mp3`);
- it plays for 4 hours or more, or for 2 hours or more across files averaging 15 minutes or more.

Use `kind = "audiobook"` for a folder that only holds audiobooks, to treat all of its audio as books.

### Naming formats

A format is a path template where `/` separates folders:

| Syntax | Meaning |
| --- | --- |
| `{show}` | A variable. Rendering fails if it is missing |
| `[ - {episode_title}]` | An optional group, dropped if any variable inside is missing. Groups can nest |
| `{season:02}` | Zero-pad a number to that width |
| `{title:upper}`, `{title:lower}` | Change the case |
| `{title:sort}` | Move a leading article: "The Office" becomes "Office, The" |
| `{title:initial}` | First letter (`#` for digits), for `A-Z` folders |
| `\[`, `\{`, `\\` | A literal character |
| trailing `/` | The format names a folder, and files keep their original names inside it |

The extension is appended automatically unless the format uses `{ext}`. Names are made safe for any filesystem or SMB share: `: ` becomes ` - `, `?*<>|"` are removed, and each component is capped at 255 bytes.

**Defaults**

| Kind | Format |
| --- | --- |
| TV | `{show}[ ({year})]/Season {season:02}/{show} - S{season:02}E{episode:02}[-E{episode_end:02}][ - {episode_title}]` |
| TV (by date) | `{show}[ ({year})]/Season {season}/{show} - {air_date}[ - {episode_title}]` |
| TV (absolute) | `{show}[ ({year})]/{show} - {absolute:02}[ - {episode_title}]` |
| Movie | `{title}[ ({year})]/{title}[ ({year})][ - pt{part}]` |
| Ebook | `{author}/[{series}/]{title}[ - Part {part}]` |
| Audiobook | `{author}/[{series}/][{series_index} - ]{title}[/Part {part}]/` |

**Variables**

| Group | Variables |
| --- | --- |
| Every file | `original_name` (file stem), `ext`, `parent` (folder name) |
| Video | `resolution`, `source`, `vcodec`, `acodec`, `hdr`, `edition`, `group` |
| TV | `show`, `year`, `season`, `episode`, `episode_end`, `absolute`, `air_date`, `episode_title`, `tmdb_id`, `episode_air_date` |
| Movie | `title`, `year`, `part`, `tmdb_id` |
| Books | `title`, `author`, `series`, `series_index`, `year`, `isbn`, `asin`, `narrator`, `language`, `part`, `parts` |
| Generic | regex captures `{1}`, `{2}`, ... and named groups `(?P<name>...)` |

Example: a Plex-style movie folder with the TMDB id: `{title} ({year}) \{tmdb-{tmdb_id}\}/{title} ({year})`.

## Metadata

- **TMDB** (movies and TV) is used only when `tmdb_api_key` is set. Get a free key at [themoviedb.org](https://www.themoviedb.org/settings/api).
- **rreading-glasses** (books) is the public `https://api.bookinfo.pro` by default. Lookups go by ISBN, then ASIN, then title and author. You can self-host it, or set `books_url = ""` for offline mode.
- **Audible** (audiobooks) is asked first for audiobooks, through its public catalog API (no account needed): by ASIN, then title and author. It adds narrators, series and the Audible ASIN; rreading-glasses is the fallback. Pick the store with `audible_region`, or set it to `""` to turn it off.
- Responses are cached in the database for `cache_ttl_hours`. A lookup that fails, is rate-limited or doesn't clearly match keeps the name parsed from the file. Nothing is ever renamed after a guess.

## Review UI

Ideally you never open it. When `afrs` cannot identify a download with confidence, it does not guess: it holds the download for review. You fix it in a small web page, and `afrs` places it as usual, with its journal entry, sidecars and undo.

It is an [axum](https://github.com/tokio-rs/axum) server with pages rendered on the server by [Maud](https://maud.lambda.xyz): plain HTML forms that work without JavaScript, every value escaped at compile time. Pages are gzipped; the stylesheet and script are linked by content hash and cached by the browser for good.

```toml
[web]
listen = "0.0.0.0:8080"
password = "change me"     # optional HTTP basic auth (any user name)
```

In Docker, set `AF_WEB_LISTEN: 0.0.0.0:8080` and publish the port. Without a password, anyone who can reach the port can rename your files, so put a password on it or keep it on a trusted network or behind your reverse proxy.

A download is held when:

- its name cannot be parsed (no season/episode for `kind = "tv"`, no movie or book title);
- the metadata provider (TMDB, rreading-glasses) finds no clear match, or the lookup fails. A failed lookup is retried automatically at the next scan;
  books and audiobooks whose own metadata (EPUB package or audio tags) already fills every required field of the naming format are placed from those tags instead;
- the naming format needs a variable that was not found;
- the file action fails (for example, permission denied).

Files that a watch does not handle (samples, unknown file types) are not held. Without a metadata provider configured, the parsed name is trusted as before.

For each held item you can:

- correct the kind and variables (`show`, `season`, `title`, ...), optionally look them up online again, preview the resulting path and **Apply**;
- set an exact destination inside the library instead;
- **Retry automatic** after a config change;
- **Dismiss** it. A dismissed file is left alone until it changes.

### Adding an item by hand

Sometimes the metadata provider doesn't know a book, or a download got the wrong name. You can import any file or folder from a watch folder with your own data. Click **+ Add item** in the review UI and browse the watch folders, or paste a path. Then fill in the variables yourself (`title`, `author`, `series`, `series_index`, `year`, ...), **Preview**, and **Apply**. Values detected from the file name and embedded tags are filled in to start from. A folder moves as one unit and keeps its inner layout. While the item waits in the list, automatic processing leaves it alone. **Cancel** sends it back to automatic processing. Something afrs placed before shows **Re-import**: **Apply** undoes the earlier placement and puts it where you say, and **Cancel** leaves the earlier placement as it was. Tick **Not placed only** to hide what is already in a library. The review list, the folder browser and **History** each have a search bar.

The same works without the web UI:

```bash
afrs import "/data/downloads/books/scan_0042.pdf" --kind ebook \
  --set title="The Lost Book" --set author="Jane Doe" --set series="Saga" --set series_index=2
```

Detected values are kept unless you `--set` them, and `--set key=` (empty) removes one. Add `--action test` to only print where it would go, `--lookup` to also query the metadata provider with your values, and `--format`/`--dest` to override the naming. The file must be inside a watch input; to add something new, put it there first. Something already placed can be imported again: its earlier placement (with its sidecars) is undone first, only once the new one is about to be placed.

### History

The **History** page lists what `afrs` placed, newest first, one card per batch (a file with its sidecars, or an audiobook folder). **Undo** reverts a batch, exactly like `afrs undo`, and works while the daemon runs.

Held items are kept in the database. `general.uncertain` chooses the behaviour: `hold`, or `place` (use the parsed name, as without the UI). It defaults to `hold` when `web.listen` is set and `place` otherwise.

## CLI

```
afrs watch                     # daemon (the container's default command)
afrs run [PATHS...]            # process inputs (or the given paths) once and exit
afrs run --action test         # dry run: print what would happen
afrs import PATH --kind ebook --set title=... --set author=...
                               # place one file or folder with your own metadata
afrs check-config              # validate the configuration
afrs undo [--last N]           # revert the last N batches (default 1)
```

`undo` removes hardlinks, copies and symlinks, and moves moved files back. It never deletes the only copy of a file: if the download was deleted meanwhile, the library file is moved back instead. Stop the daemon before you undo, otherwise the next rescan processes the files again.

## Building

```bash
cargo build --release
```

```bash
docker build -t afrs .
```

Behind a TLS-intercepting proxy, pass its CA bundle as a build secret:

```bash
docker build --secret id=cacert,src=/path/to/ca.crt -t afrs .
```

Tests: `cargo test`. The parser snapshot is in `tests/snapshots/`; after an intended parser change, review it with `cargo insta review`.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
