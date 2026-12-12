# gogdl-quarked — design

Date: 2026-12-12
Status: implemented

## Problem

Quark uses Heroic's `gogdl` for GOG installation and cloud saves. That creates
three problems:

1. Quark depends on an external Python project and a Python interpreter.
2. Quark shells out and parses human-readable output. Version changes break it.
3. GOG library, achievements and playtime are reimplemented in Quark because
   `gogdl` exposes no command for them.

`gogdl-quarked` is a Rust rewrite owned by the Quark ecosystem. It replaces the
external dependency with a library Quark can call in-process, while keeping a
CLI that accepts the current `gogdl` arguments during the migration.

## Goals

- Download Windows GOG games on Linux, with verification and resume.
- List, upload, download, synchronize and clear GOG cloud saves.
- Read and unlock GOG achievements.
- Read total playtime and publish a play session.
- List the owned GOG library.
- Store tokens in the existing gogdl auth JSON format.
- Ship as a single Linux x86_64 executable, with no Python and no runtime
  dependency.
- Offer a stable Rust API for Quark and other launchers.
- Write a `goggame-<id>.info` file so a launcher can detect the installation
  and its executables without guessing.

## Non-goals

- Windows and macOS support.
- Native Linux or macOS game builds. Windows builds are downloaded.
- Launching games through Wine or Proton. Quark keeps that responsibility.
- DRM removal or licence bypass.
- Depot generation 1 and xdelta patches in the first release. Generation 2
  chunks are downloaded and verified; a changed file is downloaded again.
- Redistributable installation. Proton supplies the common runtimes; the
  limitation is documented.

## Architecture

Two crates:

| Crate | Role |
| --- | --- |
| `gogdl-core` | Auth, HTTP, library, builds, installer, cloud saves, achievements, playtime. No CLI. |
| `gogdl-quarked` (binary `gogdl`) | Argument parsing, compatibility commands, human and JSON output. |

The core has no async runtime and no global state. `GogClient` owns an HTTP
client and an auth store. Every public operation returns typed data or a typed
error. A `ProgressSink` trait carries progress to the caller; the CLI implements
it, and Quark can implement it with an event sender.

### Authentication

The auth file keeps the gogdl layout:

```json
{
  "46899977096215655": {
    "access_token": "…",
    "expires_in": 3600,
    "refresh_token": "…",
    "loginTime": 1765500000.0,
    "user_id": "…",
    "session_id": "…"
  }
}
```

Tokens are refreshed 60 seconds before expiry. Cloud saves use the per-build
`clientId`/`clientSecret` returned by the build metadata, with the base refresh
token and `without_new_session=1`, as Galaxy does. Writes are atomic and mode
`0600`. Unknown fields are preserved so a newer gogdl or Quark client does not
lose data.

### Installation

1. Read builds for `windows`, generation 2.
2. Select the default branch, a named branch, or an explicit build id.
3. Read the zlib-compressed build metadata.
4. Select base and DLC depots by ownership, language and 64-bit preference.
5. Read each depot manifest from the CDN.
6. Read a secure link for each product.
7. Plan files, directories and symlinks.
8. Verify existing files chunk by chunk; download only missing or corrupt
   chunks into their final offsets.
9. Set executable bits, create symlinks, write `.info`/`.id`, delete files that
   are no longer part of the build, and write the install state.

Chunks are zlib streams. The compressed MD5, the decompressed MD5 and the
decompressed size are checked before a chunk is written. Writes use positioned
I/O, so workers can fill one file in parallel without a writer bottleneck.

The install root is `--path/<installDirectory>`, matching gogdl. The state file
lives in `<install>/.gogdl-quarked/state.json`. Official `goggame-<id>.info` and
`goggame-<id>.id` files from the depot are preserved; generated metadata is
written at the install root only when the depot does not provide it.

### Cloud saves

The cloud object name is `<dir>/<relative path>`. Uploads are gzip streams with
mtime 0 and are hashed on the compressed bytes, matching gogdl. A sync compares
local mtimes and cloud `last_modified` with the stored timestamp. A file changed
on both sides is a conflict and nothing is changed. Force modes resolve it.
The CLI prints the new timestamp on the last stdout line, as gogdl does.

### Achievements and playtime

Achievements use `gameplay.gog.com/clients/<product>/users/<user>/achievements`.
Hidden locked achievements are omitted. An unlock accepts a key, a name or a
numeric id and posts to the achievement endpoint. Playtime reads the Galaxy
session list and posts finished sessions in whole minutes, which is the same
request Heroic uses.

## Error handling

Typed errors: auth, HTTP/network, invalid data, unsupported platform/build,
insufficient disk, conflict, cancellation. The CLI maps them to a message on
stderr and exit code 1. Progress and logs never contain tokens.

## Testing

- Unit tests: auth file parsing, build selection, path safety, gzip hash,
  RFC 3339 timestamps, save classification, achievements parsing, playtime
  parsing, library parsing.
- Integration test: a local HTTP server serves a synthetic generation 2 build,
  two zlib chunks, a symlink and an executable. The test installs the game,
  checks the files and reruns the install to prove resume and verification.
- The GOG endpoints need a real account and are not exercised in CI.

## Compatibility

The CLI keeps these gogdl forms for Quark:

- `gogdl --auth-config-path PATH auth --code CODE`
- `gogdl --auth-config-path PATH info ID --platform windows`
- `gogdl --auth-config-path PATH download ID --path DIR --platform windows --lang en-US --skip-dlcs`
- `gogdl --auth-config-path PATH save-sync DIR ID --ts TS --platform windows [--skip-upload]`
- `gogdl --auth-config-path PATH save-clear DIR ID --platform windows`
- `gogdl --version` prints a bare semantic version.

New commands (`library`, `achievements`, `playtime`, `save list`) are additive.
The Quark migration is described in `docs/quark-integration.md`.
