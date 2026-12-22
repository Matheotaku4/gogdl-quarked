# gogdl-quarked

A from-scratch Rust client for GOG on Linux. It downloads Windows GOG games,
synchronizes cloud saves, reads and unlocks achievements, publishes playtime and
lists the owned library.

`gogdl-quarked` is part of the [Quark](https://github.com/Matheotaku4/Quark)
ecosystem. It is both:

- **`gogdl-core`** — a blocking Rust library that Quark can call in-process,
  without Python and without parsing another program's output;
- **`gogdl`** — a command-line program that is drop-in compatible with the
  commands Quark uses from [heroic-gogdl](https://github.com/Heroic-Games-Launcher/heroic-gogdl).

> **Platform:** Linux x86_64 only. There is no Windows or macOS build and no
> plan to add one. Games themselves are the **Windows** builds and are meant to
> run through Proton, Wine or another compatibility layer managed by Quark.

> **Status:** 0.1.0. The download, verify, repair, cloud save, achievement,
> playtime and auth flows are covered by synthetic HTTP integration tests. Live
> installs were checked with POSTAL 2 and Call of Juarez: Gunslinger. Cloud save
> writes and achievement unlocks depend on GOG and are not part of CI. See
> [Limitations](#limitations).

---

## Contents

- [Why this project exists](#why-this-project-exists)
- [Features](#features)
- [Install](#install)
- [Quick start](#quick-start)
- [Command reference](#command-reference)
- [Use it as a Rust library](#use-it-as-a-rust-library)
- [Quark integration](#quark-integration)
- [How a download works](#how-a-download-works)
- [Files and state](#files-and-state)
- [Cloud save rules](#cloud-save-rules)
- [Achievements and playtime rules](#achievements-and-playtime-rules)
- [Security](#security)
- [Troubleshooting](#troubleshooting)
- [Development](#development)
- [Testing](#testing)
- [Limitations](#limitations)
- [License and credits](#license-and-credits)

---

## Why this project exists

Quark used Heroic's `gogdl`, a Python zipapp. That forced Quark to:

- require a Python interpreter on the user's machine;
- start a new process for every information request, install and save sync;
- parse human-readable stdout for progress, sizes and save timestamps;
- reimplement parts of the GOG API in Rust (`gog_library.rs`, achievements,
  playtime) because `gogdl` did not expose them cleanly;
- work around a shared manifest cache that could make installs fail until it was
  deleted.

`gogdl-quarked` removes that coupling. The core library owns the whole GOG
session, build metadata, depot manifests, chunk downloads, cloud saves,
achievements and playtime. Quark can depend on it directly, and the CLI keeps
the old `gogdl` surface for existing scripts and for users who do not want a
Rust dependency.

The complete migration plan is in
[docs/quark-integration.md](docs/quark-integration.md).

---

## Features

| Area | What it does |
| --- | --- |
| Authentication | Browser authorization code, token exchange, automatic refresh, `0600` auth file, gogdl-compatible JSON layout |
| Library | Owned product ids, titles, covers, packs, plus a filtered-products fallback |
| Build information | Build selection, version name, folder name, languages, owned DLCs, download/disk sizes, branches |
| Downloads | Windows generation-2 content system, zlib metadata, depot manifests, secure CDN links, parallel chunks, MD5 verification |
| Resume | Chunk-level resume from partially written files; already-good chunks are skipped |
| Repair | Full chunk verification and replacement, even when the file size matches |
| Install metadata | Official GOG `goggame-<id>.info`/`.id` files are kept; generated ones fill gaps, so Quark and Heroic-style launchers detect the install and its executable |
| DLC | Base only, every owned DLC, specific DLC ids, DLC-only installs |
| Cloud saves | List, two-way sync, upload-only, download-only, forced upload/download, conflict detection, cloud clear |
| Save format | Per-file gzip with `mtime=0` and the same MD5 object name as gogdl, so existing cloud saves are compatible |
| Achievements | List visible achievements, keep hidden ones hidden until unlocked, unlock by key/name/id, report rarity and progress |
| Playtime | Read sessions and total time, publish a finished session in whole minutes |
| Errors | Typed errors for auth, ownership, missing builds, checksum, I/O, path safety and cancellation |
| CLI compatibility | `--auth-config-path`, `info`, `download`, `save-sync`, `save-clear`, `--version` and the `Progress:` line Quark already parses |

### Not included

- Running the game. Quark selects the executable from `goggame-<id>.info` and
  starts it with Proton.
- Generation-1 content system, xdelta patch files and redistributable installers.
- Linux or macOS game builds.
- A GUI. This is a library plus a CLI.

---

## Install

### Prebuilt binary

The release artifact is a static musl executable:

```text
dist/gogdl-quarked-linux-x86_64
dist/gogdl-quarked-linux-x86_64.sha256
```

Download both files from the GitHub release, then:

```bash
sha256sum -c gogdl-quarked-linux-x86_64.sha256
install -Dm755 gogdl-quarked-linux-x86_64 ~/.local/bin/gogdl
gogdl --version
# 0.1.0
```

A release is published by pushing a tag that matches the Cargo version:

```bash
git tag v0.1.0
git push origin v0.1.0
```

The `Release` workflow runs the tests, builds the musl binary and attaches the
binary and checksum to the GitHub release.

It runs on any x86_64 Linux distribution with no shared libraries, no Python and
no Rust installation.

### Build from source

Requirements: Rust 1.82 or newer, a C compiler (for `ring`), and the usual
build tools.

```bash
cargo build --release
./target/release/gogdl --version
```

### Reproducible static build

The release script builds the static target and writes the checksum:

```bash
./scripts/build-release.sh
```

The script finds `x86_64-linux-musl-gcc` or `musl-gcc`. To choose a compiler:

```bash
MUSL_CC=x86_64-linux-musl-gcc ./scripts/build-release.sh
```

Without a musl toolchain, use the dynamically linked GNU build:

```bash
TARGET=x86_64-unknown-linux-gnu ./scripts/build-release.sh
```

The output is always `dist/gogdl-quarked-linux-x86_64`.

---

## Quick start

### 1. Sign in

```bash
gogdl auth --url
```

Open the printed URL, approve the GOG login, copy the `code` parameter from the
redirect URL, then:

```bash
gogdl auth --code 'THE_CODE'
gogdl auth --status
```

The default auth file is `$XDG_CONFIG_HOME/gogdl-quarked/auth.json`
(`~/.config/gogdl-quarked/auth.json` when `XDG_CONFIG_HOME` is unset). Quark
passes its own path with `--auth-config-path`.

### 2. Find the product id

```bash
gogdl library
gogdl library --json | jq '.[] | select(.title | test("Cyberpunk"; "i"))'
```

### 3. Inspect the build

```bash
gogdl info 1423049311 --platform windows --lang en-US
```

### 4. Download

```bash
gogdl download 1423049311 \
  --path "$HOME/Games" \
  --platform windows \
  --lang en-US \
  --skip-dlcs
```

The game is written to `$HOME/Games/<GOG folder name>`. Progress is printed as:

```text
Progress: 42.10% (12.3/29.2 GiB) 18.4 MiB/s ETA 00:04:12
```

### 5. Synchronize cloud saves

Quark keeps the timestamp returned by the previous sync and passes it back with
`--ts`:

```bash
gogdl save-sync "$HOME/Games/Cyberpunk 2077/saves" 1423049311 \
  --ts 0 \
  --platform windows
```

The last line on stdout is the timestamp to store for the next sync. Uploads,
downloads, deletions and conflicts are summarized on stderr.

### 6. Achievements and playtime

```bash
gogdl achievements 1423049311
gogdl achievements 1423049311 --unlock ACH_WIN_THE_GAME

gogdl playtime 1423049311
gogdl playtime 1423049311 --post --seconds 5400
```

---

## Command reference

Global options work before or after the subcommand:

| Option | Meaning |
| --- | --- |
| `--auth-config-path <PATH>` | Use this gogdl-compatible auth JSON file |
| `--json` | Emit machine-readable JSON where the command supports it |
| `-q`, `--quiet` | Suppress informational messages on stderr |
| `-v`, `--version` | Print the bare semantic version (`0.1.0`) |
| `-h`, `--help` | Print help |

Exit status: `0` on success (including a save conflict, which is a valid
outcome), `1` on any error. Errors are written to stderr as `error: ...`.

### `auth`

| Command | Effect |
| --- | --- |
| `gogdl auth --url` | Print the GOG authorization URL |
| `gogdl auth --code <CODE>` | Exchange the code and write the session |
| `gogdl auth --status` | Print `logged_in`, `expired`, `expires_at`, `user_id` and `auth_path` |
| `gogdl auth --logout` | Remove the session for this client |

`auth --status` always prints JSON. Without `--status` or `--json`, `auth`
prints a short human-readable session summary. `--url` always prints the URL as
text.

```json
{
  "auth_path": "/home/me/.config/gogdl-quarked/auth.json",
  "expired": false,
  "expires_at": "2026-12-19T12:00:00Z",
  "logged_in": true,
  "sign_in_url": "https://auth.gog.com/auth?...",
  "user_id": "123456789"
}
```

`--code` prints `Signed in to GOG` by default. With `--json` it prints
`{"ok":true,"user_id":"...","expires_in":...}`. Tokens are never printed.

### `library`

```bash
gogdl library            # table: id, type, title
gogdl library --json     # array of objects
```

```json
[
  {
    "id": "1423049311",
    "title": "Cyberpunk 2077",
    "cover_url": "https://images.gog.com/...",
    "game_type": "game"
  }
]
```

`game_type` is `game`, `pack` or `other`. A pack has no build of its own; use
the product id of the game inside it.

### `info`

```bash
gogdl info <ID> [--platform windows] [--lang en-US] [--build ID] [--branch NAME] [--password VALUE]
```

Only `windows` is accepted. `info` always prints the gogdl-compatible JSON
shape, with or without `--json`:

```json
{
  "size": {
    "en-US": { "download_size": 29123456789, "disk_size": 71234567890 },
    "*": { "download_size": 29123456789, "disk_size": 71234567890 }
  },
  "install_size": 71234567890,
  "dlcs": [
    {
      "id": "1234567890",
      "title": "Phantom Liberty",
      "size": {
        "en-US": { "download_size": 12345678901, "disk_size": 23456789012 },
        "*": { "download_size": 12345678901, "disk_size": 23456789012 }
      }
    }
  ],
  "buildId": "5987654321",
  "languages": ["en-US", "fr-FR", "de-DE"],
  "folder_name": "Cyberpunk 2077",
  "dependencies": ["gog-redist-1"],
  "versionEtag": "0x...",
  "versionName": "2.21",
  "available_branches": [null, "experimental"],
  "platform": "windows"
}
```

`size` is the base game's language map; `*` is the total. Each DLC has its own
`size` map. `install_size` is the base game's installed size, and is convenient
for launchers that check free space without walking the map.
`available_branches` can contain `null` for the default branch.

### `download`, `repair`, `verify`

```bash
gogdl download <ID> --path <PARENT> [options]
gogdl repair   <ID> --path <PARENT> [options]
gogdl verify   <ID> --path <PARENT> [options]
```

| Option | Meaning |
| --- | --- |
| `-p`, `--path <PATH>` | Parent directory. The GOG folder name is appended |
| `--platform <PLATFORM>` | `windows` only; other values are rejected |
| `-l`, `--lang <LANG>` | Language code, default `en-US` |
| `-b`, `--build <ID>` | Pin a build id instead of taking the newest |
| `--branch <NAME>` | Build branch |
| `--password <VALUE>` | Password for a protected branch |
| `--skip-dlcs` | Base game only (default) |
| `--with-dlcs` | Every owned DLC |
| `--dlcs <ID,ID>` | Specific DLCs |
| `--dlc-only` | Leave the base game depots out |
| `--support <PATH>` | Support folder, default `<install>/gog-support` |
| `--max-workers <N>` | Chunk workers, `0` = CPU count |
| `--dry-run` | Print the plan, download nothing |
| `--force` | Ignore existing data and download every chunk |

- `download` writes missing chunks, verifies the MD5 of every chunk it fetches,
  resumes partial files, writes symlinks, executable bits and install metadata.
  A file with the expected size is trusted, so a normal update stays fast.
- `repair` verifies every chunk, even when a file size matches, and downloads
  only what is broken.
- `verify` checks the install without writing anything and prints a report. It
  exits with `1` if files are missing or corrupted.

`download` and `repair` print progress on stdout and a JSON report with
`--json`. `--dry-run` prints the resolved `InstallPlan`:

```json
{
  "product_id": "1423049311",
  "build_id": "5987654321",
  "version_name": "2.21",
  "folder_name": "Cyberpunk 2077",
  "install_dir": "/home/me/Games/Cyberpunk 2077",
  "support_dir": "/home/me/Games/Cyberpunk 2077/gog-support",
  "files": 1234,
  "dirs": 56,
  "links": 2,
  "download_size": 29123456789,
  "disk_size": 71234567890,
  "languages": ["en-US", "fr-FR"],
  "dlcs": []
}
```

A completed install reports `files_total`, `files_unchanged`,
`chunks_downloaded`, `chunks_reused`, `bytes_downloaded`, `bytes_written` and
`duration_ms`.

### Cloud saves

The gogdl-compatible commands are the ones Quark calls:

```bash
gogdl save-sync  <LOCAL_DIR> <ID> [--ts UNIX_SECONDS] [options]
gogdl save-clear <LOCAL_DIR> <ID> [options]
```

| Option | Meaning |
| --- | --- |
| `--ts <UNIX_SECONDS>` | Timestamp returned by the previous sync, default `0` |
| `--name <DIR>` | Cloud save directory, default `__default` |
| `--os <PLATFORM>` | Platform whose build carries the cloud client id; default `windows` |
| `--skip-upload` | Never upload; a sync that would upload returns `none` |
| `--skip-download` | Never download; a sync that would download returns `none` |
| `--force-upload` | Upload every local file |
| `--force-download` | Download every cloud file |

The last line on stdout is the new timestamp. Store it. With `--json`, the full
report is printed instead:

```json
{
  "action": "upload",
  "timestamp": 1765540000.0,
  "uploaded": 3,
  "downloaded": 0,
  "deleted_remote": 0,
  "deleted_local": 0,
  "local_files": 3,
  "cloud_files": 2,
  "notes": []
}
```

`action` is `upload`, `download`, `none` or `conflict`. On conflict nothing is
touched, the previous timestamp is returned unchanged and the exit status is
still `0`; the message contains `in conflict`.

The nested form exposes the same code:

```bash
gogdl save list  <ID> [--name DIR] [--os windows]
gogdl save sync  <LOCAL_DIR> <ID> [same options as save-sync]
gogdl save clear <ID> [--name DIR] [--os windows]
```

`save list --json` prints `[{ "name": "...", "size": 1234, "last_modified": "..." }]`.
`save clear` asks for no confirmation: it deletes the selected cloud directory.
The top-level `save-clear` keeps gogdl's positional signature and ignores the
local path.

### `achievements`

```bash
gogdl achievements <ID> [--unlock KEY_OR_NAME_OR_ID] [--json]
```

Without `--unlock`, prints the list. Hidden achievements stay hidden until
unlocked. With `--unlock`, prints an `UnlockOutcome`:

```json
{ "Unlocked": { "id": "42", "name": "The Win" } }
```

or `{ "AlreadyUnlocked": { ... } }`.

The list contains `product_id`, `total`, `unlocked`, `hidden` and `items`.
Each item has `key`, `id`, `name`, `description`, `unlocked`, `unlocked_at`,
`rarity` (0–100 as published by GOG), `icon_url`, `hidden` and `progress`
(0.0–1.0).

### `playtime`

```bash
gogdl playtime <ID>                         # total
gogdl playtime <ID> --post --seconds 5400   # publish a session
gogdl playtime <ID> --post --seconds 5400 --start 1765530000
```

`--post` sends one finished session. Sessions shorter than 60 seconds are
ignored, as in Galaxy. `--start` defaults to `now - seconds`. The reported total
has `seconds`, `minutes` and `sessions` fields.

---

## Use it as a Rust library

Add the core crate. A path dependency is shown; a git dependency on a tag works
the same way.

```toml
[dependencies]
gogdl-core = { path = "../gogdl-quarked/crates/gogdl-core" }
```

```rust
use gogdl_core::{GogClient, GogOptions, InstallRequest, NoopProgress, SaveSyncRequest};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = GogClient::with_options(GogOptions::default())?;

    for game in client.library()? {
        println!("{} {}", game.id, game.title);
    }

    let request = InstallRequest::new("1423049311", "/home/me/Games");

    let plan = client.install_plan(&request)?;
    println!("{} bytes to download", plan.download_size);

    let report = client.install(&request, &NoopProgress)?;
    println!("installed {} files in {} ms", report.files_total, report.duration_ms);
    Ok(())
}
```

`InstallRequest::new` sets Windows, `en-US`, no DLC, the CPU worker count and no
cancellation. Override fields with struct update syntax.

For cancellation and progress, implement `ProgressSink`:

```rust
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use gogdl_core::{DownloadProgress, ProgressSink};

struct AppProgress {
    cancel: Arc<AtomicBool>,
}

impl ProgressSink for AppProgress {
    fn on_progress(&self, progress: DownloadProgress) {
        println!("{:?} {}/{}", progress.phase, progress.downloaded, progress.total);
    }
    fn on_message(&self, message: &str) {
        eprintln!("{message}");
    }
}

fn cancel_button(cancel: &Arc<AtomicBool>) {
    cancel.store(true, Ordering::Relaxed);
}
```

The sink is called from worker threads; keep it fast and lock only briefly.

Cloud saves:

```rust
use gogdl_core::{SaveSyncRequest, SaveAction};

let report = client.save_sync(&SaveSyncRequest::new(
    "1423049311",
    "/home/me/Games/Cyberpunk 2077/saves",
    0.0,
))?;
if report.action == SaveAction::Conflict {
    // Show both sides to the user; nothing was changed.
}
store_timestamp(report.timestamp);
```

`GogClient` is `Clone`; clones share the HTTP client and auth store. The auth
file lock is process-local. If Quark and a CLI process write the same auth file
at the same time, atomic rename makes the last write win; use one writer per
session when possible.

Full request and report types are documented on the public items of
`gogdl-core`. Start at `lib.rs` and the `download`, `saves`, `achievements`,
`playtime` and `library` modules.

---

## Quark integration

Recommended: depend on `gogdl-core` and delete the subprocess adapter. The core
covers every GOG operation Quark performs, including the library, achievements
and playtime code that currently duplicates GOG endpoints in Rust.

Short term, the static `gogdl` binary is a drop-in replacement: point the
managed tool at this repository's release asset, stop wrapping it with
`python3`, and keep the existing argument list. The CLI accepts exactly the
calls Quark makes.

See [docs/quark-integration.md](docs/quark-integration.md) for the current
coupling analysis, the file-by-file migration, the compatibility matrix and a
rollout plan.

---

## How a download works

1. The account's owned product ids are read from the embed API.
2. Builds are read from the content-system API and decompressed from zlib.
3. The selected build's metadata gives the install directory, languages,
   products, depot ids and manifest ids.
4. Each depot manifest is fetched and parsed. Paths are sanitized; absolute
   paths, `..`, devices and escaping symlinks are rejected.
5. Chunk hashes and compressed sizes become the install plan.
6. The plan is compared with the files on disk. Matching sizes and chunk hashes
   are reused; only missing or corrupt chunks are fetched.
7. Secure links are requested for the selected build, then chunks are fetched
   from the CDN with a bounded worker pool and written at their exact offsets.
8. New files and directories are installed atomically where possible; symlinks
   and executable bits are applied.
9. Official `goggame-<id>.info`/`.id` files are kept; generated metadata is
   added only when the depot does not provide it. `.gogdl-quarked/state.json` is
   written, so the install is self-describing and can be repaired or resumed.
10. Cloud saves use the build's client id/secret to obtain a cloud token, then
    list, upload, download or delete gzip objects in the cloud storage API.

Only the generation-2 Windows content system is implemented. A product that
publishes only generation-1 data returns an `unsupported` error instead of
silently producing a broken install.

---

## Files and state

| Path | Purpose |
| --- | --- |
| `$XDG_CONFIG_HOME/gogdl-quarked/auth.json` | Default session. Override with `--auth-config-path` or `GOGDL_QUARKED_AUTH` |
| `<install>/.gogdl-quarked/state.json` | Installed product/build id, version name, file list and support-file list |
| `<install>/goggame-<id>.info` | Official GOG launcher metadata when the depot ships it; otherwise generated with a primary task and its working directory |
| `<install>/goggame-<id>.id` | Official `.id` when present; otherwise a small `buildId`/`versionName` identity file |
| `<install>/gog-support/` | Support folder, unless `--support` is given |
| `/tmp` or the save folder | Temporary `.gogdl-quarked-save-*.tmp` files, removed after each write |

The auth file keeps the gogdl layout: a JSON object keyed by client id, with
`access_token`, `refresh_token`, `expires_in`, `loginTime`, `user_id`,
`session_id` and `token_type`. Other client entries are preserved, and unknown
fields inside the active entry survive a refresh. The file is written with mode
`0600`.

There is no global manifest cache and no cache directory to clear. Build
metadata lives in memory for one command. This removes the stale-cache failure
that required deleting `heroic_gogdl/manifests`.

---

## Cloud save rules

- A save directory is flat from the API's point of view: `slot1/a.sav` is
  uploaded as object `slot1/a.sav`.
- Each file is gzip-compressed with `mtime=0` and OS byte `3` (Unix), then named
  by the MD5 of the compressed bytes. This matches gogdl and Python's
  `gzip.compress(..., mtime=0)`, so existing objects are found unchanged.
- The local mtime is the comparison key. A local file newer than the previous
  sync timestamp is a local change; a cloud object newer than it is a remote
  change.
- Both sides changed → conflict. Nothing is written. Resolve with
  `--force-upload` or `--force-download`, or let the user choose in Quark.
- A file deleted on one side is deleted on the other side only when the
  remaining copy is unchanged since the last sync and at least one file remains
  on the deleting side. If the remaining copy changed, it is restored. Deletions
  of different files on both sides are a conflict.
- An empty local folder restores the cloud folder. An empty cloud namespace
  uploads the local folder. This protects cloud saves from a wrong `--path` or
  a new install.
- Symlinks, empty directories and temporary files are skipped.
- GOG's placeholder object hash is recognized and never treated as a real save.
- If a game publishes no cloud client id, the command returns a clear
  `unsupported` error. Cloud saves are a per-game GOG feature, not a global one.

The timestamp is a `f64` Unix time. Quark can keep storing it as `i64` seconds;
sub-second precision is preserved in the JSON report.

---

## Achievements and playtime rules

- Achievements come from the gameplay API. Locked hidden achievements are not
  returned, matching the GOG web page; the `hidden` count is still reported.
- `rarity` is used as published by GOG (0–100). A missing rarity stays `null`.
- `progress` is 0.0–1.0.
- Unlock accepts the Galaxy key, the display name or the numeric id. An
  already-unlocked achievement is reported, not treated as an error. A `403`
  on unlock is not an expired session: GOG normally accepts unlocks during a
  running game session, and reports this as `GOG refused ...`.
- Playtime is read from both the client-scoped and game-scoped session
  endpoints. If neither publishes a total, the core falls back to the
  `matchedGameStats` block of the public GOG profile page. A `404` on the first
  session endpoint still falls back to the second before the profile page.
- Publishing sends `minutes` (whole minutes). Less than 60 seconds is a no-op,
  matching Galaxy. `--start` defaults to the current time minus the session
  length.

---

## Security

- HTTPS only by default, via rustls. Endpoint overrides are public for tests
  and self-hosted deployments; do not point them at an untrusted HTTP server.
- `GOGDL_QUARKED_TEST_ENDPOINTS` is reserved for tests. It only accepts
  loopback HTTP addresses and refuses every other address, and every redirect
  to a non-local host, before reading a token or sending a request.
- Tokens are written with mode `0600` and never printed. `auth --code` prints a
  confirmation or non-secret account metadata, never a token.
- The auth file is updated with an atomic rename, so a crash cannot leave a
  half-written token file.
- Depot paths and save paths are validated before any write. Absolute paths,
  `..`, NUL bytes and symlinks in install paths are rejected.
- Chunk sizes are bounded before allocation; compressed metadata is bounded
  before decompression.
- The CLI runs no shell commands. It talks only to GOG endpoints over HTTPS.
- This project does not bypass DRM, ownership checks or regional restrictions.
  It downloads builds that the signed-in account owns.

Report security issues privately to the repository owner rather than in a public
issue when they involve tokens, path traversal or arbitrary file writes.

---

## Troubleshooting

### `GOG authentication required`

The auth file is missing, expired without a refresh token, or refused by GOG.

### `GOG refused the achievement unlock`

The session is valid, but GOG refused a manual unlock (HTTP 403). GOG normally
accepts unlocks during a running game session. Start the game through Quark and
unlock the achievement in game, or retry while the game is running.
Run `gogdl auth --url`, then `gogdl auth --code ...`. For Quark, check that
Quark and the CLI use the same `--auth-config-path`.

### `GOG account does not own product ...`

The signed-in account does not own the id, or the id is a pack/DLC that is not
sold separately. Use the base game id from `gogdl library`.

### `unsupported: no Windows build ...`

The product has no generation-2 Windows build (often an Amazon/Luna pack, a
soundtrack, or a Mac-only release). Packs need the game id inside them.

### `unsupported: generation 1 ...`

Only the generation-2 content system is implemented. This is a known limitation,
not a corrupt install.

### The language is not available

`info` lists `languages`. If the requested language is not there, GOG selected a
different one. Pass one from the list.

### Cloud save sync says `in conflict`

Both local and cloud files changed since the stored `--ts`. Nothing was written.
Choose a side with `--force-upload` or `--force-download`. Quark should present
this choice to the user.

### `unsupported: this game does not publish cloud save credentials`

GOG has no cloud save client for that build. The game may still save locally.
There is no generic workaround.

### A download stops at a checksum error

The chunk is retried a few times, then the command fails. Re-run it: valid
chunks are kept and only the failing chunk is fetched again. If it persists,
check disk health and free space, or use `--force`.

### Not enough disk space

The plan checks free space before writing. `--dry-run` prints `download_size`
and `disk_size`; the installed size is usually much larger than the compressed
download.

### Progress looks wrong in Quark

The CLI prints `Progress: 42.10% (12.3/29.2 GiB) ...`. Quark's parser accepts
this Legendary-compatible form. If a future Quark parser expects raw bytes, the
core's `DownloadProgress` exposes `downloaded` and `total` directly.

### The binary will not start on an old distribution

Use the static musl artifact. The GNU build needs the glibc of the build machine
or newer.

---

## Development

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
```

The release workflow is in `.github/workflows/release.yml`. It runs on a `v*`
tag, checks that the tag matches the Cargo version, runs the tests, builds with
`scripts/build-release.sh`, and publishes the binary and checksum.

Design notes: [docs/superpowers/specs/2026-12-12-gogdl-quarked-design.md](docs/superpowers/specs/2026-12-12-gogdl-quarked-design.md).

---

## Testing

The test suite uses local HTTP servers; no GOG account is needed:

- `crates/gogdl-core/tests/auth.rs` — expired token refresh, refresh-token
  preservation, logout isolation;
- `crates/gogdl-core/tests/install.rs` — real files, symlinks, executable bits,
  `.info`, resume, repair, unsafe depot paths;
- `crates/gogdl-core/tests/saves.rs` — upload, download, conflict, clear,
  gzip/MD5 compatibility;
- `crates/gogdl-cli/tests/test_endpoints.rs` — loopback-only endpoint checks on
  the real `gogdl` binary: local addresses accepted, non-local addresses and
  redirects refused, no request sent when the configuration is refused;
- unit tests for metadata parsing, timestamps, path safety, playtime, rarity
  and endpoint validation.

### Test endpoint overrides

`GOGDL_QUARKED_TEST_ENDPOINTS` is **reserved for tests**. It names a JSON file
that replaces some or all GOG base addresses:

```bash
GOGDL_QUARKED_TEST_ENDPOINTS=/tmp/endpoints.json gogdl save-sync /saves 100 --ts 0
```

The object keys are the `Endpoints` field names: `auth`, `embed`, `api`,
`content_system`, `cdn`, `cloud`, `gameplay` and `users`. Missing keys keep
their production value. Only loopback HTTP addresses with an explicit port are
accepted:

```text
http://127.0.0.1:<port>
http://localhost:<port>
http://[::1]:<port>
```

Any other address (HTTPS, a remote host, another scheme) stops `gogdl` with
exit code 2 and the message
`GOGDL_QUARKED_TEST_ENDPOINTS n'accepte que la boucle locale`, before it reads
a token or sends a request. Redirects to non-local hosts are also refused.
Quark's end-to-end GOG cloud test uses this variable with a local fake server.

---

## Limitations

- Linux x86_64 only. No Windows or macOS support is planned.
- Windows game builds only. Native Linux builds are rejected.
- Generation-2 content system only. Generation 1, xdelta patches and
  redistributable installers are not implemented.
- No game launch: Quark resolves `goggame-<id>.info` and starts Proton.
- Live GOG behavior is not part of CI. GOG can change an endpoint without
  notice; the HTTP layer reports a typed error instead of guessing.
- Cloud saves depend on the game publishing cloud client credentials, exactly
  as with Heroic's gogdl.
- There is no global download cache between different install folders.
- The CLI is the compatibility surface. The Rust API may gain fields in a minor
  release; breaking changes follow semver.

---

## License and credits

MIT. See [LICENSE](LICENSE).

Protocol research and behavior compatibility are based on:

- [Heroic Games Launcher / heroic-gogdl](https://github.com/Heroic-Games-Launcher/heroic-gogdl)
  (GPL-3.0) — the reference implementation this project reimplements in Rust;
- [Quark](https://github.com/Matheotaku4/Quark) (MIT) — the target integration
  and the user-facing save/install expectations;
- [lgogdownloader](https://github.com/Sude-/lgogdownloader) — content-system and
  manifest behavior;
- the community GOG API notes used by both projects.

This repository contains no code copied from heroic-gogdl. The command names and
JSON field names are kept compatible on purpose.
