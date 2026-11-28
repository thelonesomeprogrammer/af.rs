# af.rs: automatic file rename service

`afrs` is a headless, low-footprint replacement for FileBot that is open source forever under GPL-3.0. It runs as a Docker container. It watches your download folders and sorts every new file into a clean library by hardlinking, moving, copying or symlinking it under a canonical name.

- **TV episodes and movies:** names are parsed from the file name, with optional [TMDB](https://www.themoviedb.org/) enrichment that adds canonical titles and episode names.
- **Books and audiobooks:** metadata comes from the file's embedded metadata (EPUB, audio tags) and from [rreading-glasses](https://github.com/blampe/rreading-glasses).
- **Generic files:** you write a regex and a template, for anything else.
- **Subtitles and extras:** `.srt`, `.nfo`, covers and other sidecar files move along with the main file.
- **No web UI and no database:** configuration is one TOML file plus environment variables.

> Status: early development. See the milestones below.

## Quick start

```yaml
# docker-compose.yml
services:
  afrs:
    image: ghcr.io/thelonesomeprogrammer/af.rs:latest
    user: "1000:1000"
    environment:
      AF_INPUT: /data/downloads/tv
      AF_OUTPUT: /data/media/tv
      AF_KIND: tv
      # AF_TMDB_API_KEY: "..."
    volumes:
      - ./config:/config
      - /srv/data:/data   # ONE mount for downloads and media, so hardlinks work
```

## Configuration

`afrs` reads `/config/af.toml`, or the file named by `AF_CONFIG` or `--config`. Every setting has a default. Environment variables override the file.

```toml
[general]
settle_secs = 30          # a file must be unchanged this long before it is processed
scan_interval_secs = 300  # periodic rescan (NFS/SMB fallback), 0 = off
action = "hardlink"       # hardlink | move | copy | symlink | test
conflict = "skip"         # skip | overwrite | rename_suffix | replace_if_larger
fallback_copy = true      # copy when hardlinking across filesystems is impossible
journal = "/config/journal.jsonl"
cache_dir = "/config/cache"

[metadata]
tmdb_api_key = ""         # empty = offline (names from the file name only)
language = "en-US"
books_url = "https://api.bookinfo.pro"  # rreading-glasses instance, "" = off

[[watch]]
input = "/data/downloads/tv"
output = "/data/media/tv"
kind = "tv"               # auto | tv | movie | ebook | audiobook | generic

[[watch]]
input = "/data/downloads/misc"
output = "/data/docs"
kind = "generic"
match = '(?i)^invoice_(\d{4})-(\d{2})'
format = "{1}/{2}/{original_name}"
action = "copy"           # per-watch overrides of action/conflict
```

| Environment variable | Overrides |
| --- | --- |
| `AF_CONFIG` | path of the config file |
| `AF_SETTLE_SECS`, `AF_SCAN_INTERVAL_SECS` | `general.*` |
| `AF_ACTION`, `AF_CONFLICT`, `AF_FALLBACK_COPY` | `general.*` |
| `AF_JOURNAL`, `AF_CACHE_DIR` | `general.*` |
| `AF_TMDB_API_KEY`, `AF_TMDB_URL`, `AF_LANGUAGE`, `AF_BOOKS_URL` | `metadata.*` |
| `AF_INPUT` + `AF_OUTPUT` (+ `AF_KIND`, `AF_MATCH`, `AF_FORMAT`) | adds one watch folder |
| `AF_LOG` | log filter, e.g. `afrs=debug` |

Check a config without touching any files:

```sh
afrs check-config -c /config/af.toml
```

## CLI

```
afrs watch                    # daemon (the container's default)
afrs run [PATHS...]           # process once and exit
afrs run --action test        # dry run: print what would happen
afrs check-config             # validate config
afrs undo [--last N]          # revert the last N operations
```

## Milestones

| | Goal |
| --- | --- |
| M0 | Scaffold, config, `check-config`, CI |
| M1 | Templates, actions, journal, generic kind |
| M2 | TV and movie parsing (offline) |
| M3 | TMDB enrichment and the cache |
| M4 | Books and audiobooks (embedded metadata and rreading-glasses) |
| M5 | Subtitles and extras |
| M6 | Watch daemon |
| M7 | Docker image, undo, release |

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
