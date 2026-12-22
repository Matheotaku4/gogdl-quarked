# Integrating gogdl-quarked into Quark

This document describes the current GOG integration in Quark, what it costs, and
two migration paths:

1. **Static binary drop-in** — keep the subprocess design, remove Python.
2. **In-process core** — the recommended end state: no subprocess, no stdout
   parsing, no duplicated GOG API code.

The analysis is based on Quark 2.9.0 and `heroic-gogdl` `1.4.0`. File names and
line-level behavior can change; the contracts in this document are the ones to
preserve.

---

## 1. Current architecture

```text
Quark UI
  ├── src/providers/gog.rs          GogAdapter -> Command -> python3 gogdl.pyz
  │     ├── auth --code
  │     ├── info
  │     ├── download
  │     ├── save-sync / save-clear
  │     └── --version
  ├── src/providers/tools.rs        downloads and verifies gogdl.pyz
  ├── src/providers/gog_library.rs  own auth refresh + library + achievements + playtime
  ├── src/providers/cloud_saves.rs  stores the save timestamp, parses conflict text
  └── src/providers/playtime.rs     reads/publishes playtime
```

### What Quark does today

| Area | Current mechanism | Coupling |
| --- | --- | --- |
| Tool install | `ManagedToolId::Gogdl` downloads `gogdl_linux_x86_64` from `Heroic-Games-Launcher/heroic-gogdl` and stores it as `gogdl.pyz` | Python 3 required |
| Version check | `python3 gogdl.pyz --version`, token match against the release tag | Python 3 required |
| Login | `gogdl auth --code X` with `--auth-config-path`; checks that the file changed and contains tokens | File polling |
| Library | `gogdl` does not expose it; Quark refreshes tokens and calls embed/API itself | Duplicated API |
| Info | `gogdl info ID --platform windows`, parses JSON from stdout | Text parsing |
| Install | `gogdl download ID --path DIR --platform windows --lang en-US --skip-dlcs`, parses `Progress:` lines | Text parsing |
| Install detection | `.goggame-*.info` scanning; gogdl writes `.info` only from its own manifest cache | Shared manifest cache |
| Save sync | `gogdl save-sync DIR ID --ts TS --platform windows [--skip-upload]`, reads the last numeric stdout line | Text parsing |
| Conflict | Scans stdout+stderr for `in conflict` | Message contract |
| Achievements | Quark's own gameplay API calls | Duplicated API |
| Playtime | Quark's own gameplay/profile calls | Duplicated API |
| Manifest cleanup | Deletes `heroic_gogdl/manifests/<id>` before installing | gogdl cache |

### Problems this creates

- **Python is a runtime dependency** for a native GTK application. A missing or
  broken `python3` blocks every GOG operation.
- **Progress and sizes are guessed from text.** A wording change in gogdl breaks
  the UI or the free-space check.
- **Save conflicts are detected by a substring.** The timestamp is a
  last-numeric-line heuristic.
- **Three GOG clients exist in one binary**: gogdl, `gog_library.rs` and
  `playtime.rs`. Token refresh, endpoint URLs and error handling are written
  several times.
- **The manifest cache is shared mutable state.** A stale or partial
  `heroic_gogdl/manifests` entry makes installs fail until Quark deletes it.
- **Cancellation is process-level.** Quark kills the child; it cannot stop
  between chunks or report a typed reason.
- **No in-process tests.** The best coverage is a fake binary or a fake HTTP
  server outside Quark.

---

## 2. Target architecture

```text
Quark UI
  └── src/providers/gog.rs (thin wrapper)
        └── gogdl-core::GogClient
              ├── auth + refresh
              ├── library
              ├── builds / manifests / install
              ├── cloud saves
              ├── achievements
              └── playtime
```

The CLI stays available for debugging and for users who do not embed the
library. Quark should not need it at runtime.

### Why in-process

- Typed `Result` values, not stdout contracts.
- `ProgressSink` with byte counts, phases and current file.
- `Arc<AtomicBool>` cancellation checked between chunks.
- One auth implementation, one refresh path, one set of endpoint constants.
- The library returns `.goggame-<id>.info`; Quark's existing scanner keeps
  working without a global manifest cache.
- No Python, no zipapp, no child process per save sync.

---

## 3. Compatibility contract

The CLI preserves everything Quark currently relies on. A migration can be
done in either order.

| Contract | Status |
| --- | --- |
| `--auth-config-path <PATH>` before the subcommand | Supported as a global option, before or after |
| `auth --code <CODE>` writes the same JSON layout | Supported; `0600`, atomic rename, unknown keys preserved |
| `auth --code` exit code | `0` only when the session was written |
| `info ID --platform windows` prints one JSON object | Supported; no log lines on stdout |
| `info` fields `size`, `dlcs`, `buildId`, `languages`, `folder_name`, `dependencies`, `versionEtag`, `versionName`, `available_branches` | Supported |
| `download ID --path DIR --platform windows --lang en-US --skip-dlcs` | Supported |
| Progress lines `Progress: 42.10% (12.3/29.2 GiB) ...` | Supported; Quark's parser reads this form |
| `.goggame-<id>.info` and `.id` | Official files preserved; generated only when absent |
| `save-sync DIR ID --ts TS --platform windows [--skip-upload]` | Supported; `--platform` is an alias of `--os` |
| Last stdout line is the save timestamp | Supported; exactly one number |
| Conflict text contains `in conflict` | Supported on stderr; exit code remains `0` |
| `save-clear DIR ID` | Supported; path is accepted and ignored, as in gogdl |
| `--version` prints a bare semver | Supported (`0.1.1`) |

### Deliberate differences

- **No Python tokens on stdout.** gogdl prints JSON tokens after `auth --code`;
  Quark discards that output and reads the auth file, so this is compatible and
  safer. `gogdl-quarked` prints `{"ok":true}`.
- **Progress has a percent sign.** Quark's parser accepts both with and without
  it. The `Progress:` prefix, the decimal percent and the `(x/y GiB)` size part
  are unchanged.
- **No global manifest cache.** `heroic_gogdl/manifests` is never read or
  written. Removing Quark's cleanup call is safe.
- **Typed errors.** The CLI still exits `1`, but the core exposes variants:
  `Auth`, `NotOwned`, `NotFound`, `Invalid`, `Refused`, `Unsupported`,
  `UnsafePath`, `DiskSpace`, `Cancelled`, `Network`, `Io`, `Json`, `Http`.

---

## 4. Path A — static binary drop-in

Use this if Quark should keep the subprocess boundary for now.

### 4.1 Publish the asset

Every `gogdl-quarked` release must contain:

```text
gogdl-quarked-linux-x86_64
gogdl-quarked-linux-x86_64.sha256
```

The binary is static musl, ELF x86_64, and `--version` prints the bare package
version. The release tag must match `Cargo.toml` (for example `v0.1.1`), because
Quark compares the tag with the version output.

### 4.2 Change `src/providers/tools.rs`

`ManagedToolId::repo` currently returns one repository for all tools. Give
Gogdl its own values:

```rust
fn repo(self) -> &'static str {
    match self {
        Self::Legendary => "legendary-gl/legendary",
        Self::Gogdl => "Matheotaku4/gogdl-quarked",
        Self::Ludusavi => "mtkennerly/ludusavi",
    }
}

fn asset_name(self, _tag: &str) -> Option<String> {
    match self {
        Self::Legendary => Some("legendary_linux_x64".to_string()),
        Self::Gogdl => Some("gogdl-quarked-linux-x86_64".to_string()),
        Self::Ludusavi => { /* unchanged */ }
    }
}

fn installed_name(self) -> &'static str {
    match self {
        Self::Legendary => "legendary",
        Self::Gogdl => "gogdl",
        Self::Ludusavi => "ludusavi",
    }
}

fn is_python_zipapp(self) -> bool {
    matches!(self, Self::Legendary)
}
```

Then:

- `requires_python()` becomes false for Gogdl.
- `verify_python_zipapp` is no longer called for Gogdl; `verify_elf_x86_64`
  accepts the static binary.
- `command_for_tool` runs the binary directly: `gogdl --version`.
- The `Gogdl` arm of the Python-specific tests changes to an ELF fixture, or the
  tests are rewritten for the new asset.
- The README sentence "Legendary and gogdl need `python3`" becomes "Legendary
  needs `python3`".

Nothing else changes: `GogAdapter`'s argument lists, the progress parser, the
save timestamp parser and install detection keep working.

### 4.3 Acceptance checks

```bash
# Version contract
"$TOOLS/gogdl" --version            # 0.1.1, one line
# Info contract
"$TOOLS/gogdl" --auth-config-path "$AUTH" info 1207658695 --platform windows | jq .folder_name
# Save contract
"$TOOLS/gogdl" --auth-config-path "$AUTH" save-sync /tmp/saves 1207658695 --ts 0 --platform windows
# Last line must parse as a number; stdout must contain no log line after it.
```

---

## 5. Path B — in-process core

This removes the subprocess and the duplicate API code. It is the recommended
end state.

### 5.1 Add the dependency

Inside the Quark workspace:

```toml
[dependencies]
gogdl-core = { path = "../gogdl-quarked/crates/gogdl-core", version = "0.1" }
```

If Quark vendors the repository as a submodule, keep the path relative to the
Quark manifest. Pin a tag or a commit, not a moving branch.

`gogdl-core` is blocking. Quark already runs downloads in a worker thread; keep
that boundary. Do not call `install` on the GTK main thread.

### 5.2 Create one client

```rust
use gogdl_core::{GogClient, GogOptions};

fn gog_client(auth_path: std::path::PathBuf) -> Result<GogClient, gogdl_core::Error> {
    GogClient::with_options(GogOptions {
        auth_path,
        ..GogOptions::default()
    })
}
```

`GogClient` is `Clone`. Clones share the HTTP client and the auth path. Create
one per operation, or keep one per provider manager; both are cheap.

The auth path is still `gogdl-auth.json` under Quark's data directory. The file
layout is unchanged, so an existing Quark session keeps working.

### 5.3 Login and session

```rust
// Replace the auth-file polling in GogAdapter::login_with_code.
client.login(code)?;                 // writes the auth file atomically
let status = client.auth_status()?;  // status.logged_in, status.expired
```

`login` returns `Credentials`, but Quark does not need to read tokens. Do not
log the value. Map `Error::Auth` to Quark's existing French "code expiré ou
invalide" message.

`GogAdapter::is_logged_in` becomes:

```rust
fn is_logged_in(client: &GogClient) -> bool {
    client.auth_status().map(|status| status.logged_in).unwrap_or(false)
}
```

Remove `read_tokens`, `tokens_are_expired`, `refresh_request`,
`merge_refreshed`, `usable_tokens` from `gog_library.rs`; the core owns refresh.
Keep the auth file path function.

### 5.4 Library

```rust
let games: Vec<gogdl_core::LibraryGame> = client.library()?;
```

Map to Quark's `OwnedGame`:

| Core field | Quark field |
| --- | --- |
| `id` | `id` |
| `title` | `title` |
| `cover_url` | cover URL |
| `game_type` (`game`, `pack`, `other`) | media type/rank |

Keep Quark's title cleanup, pack expansion and deduplication. The core returns
owned ids from the embed endpoint and product details from the API, with the
filtered-products fallback, which is the same strategy as `gog_library.rs`.

Do not call the core `owned_ids` and then the API again; `library` does both
with batching.

### 5.5 Info and free-space check

```rust
use gogdl_core::{InfoRequest, InstallRequest};

let info = client.game_info(&InfoRequest::new(game_id))?;
let folder = info.folder_name.clone();
let download_size = info.size.get("*").map(|size| size.download_size).unwrap_or(0);
let disk_size = info.install_size;
```

For the exact disk requirement, build a plan:

```rust
let mut request = InstallRequest::new(game_id, destination);
request.dlcs = gogdl_core::DlcSelection::default(); // base only, like --skip-dlcs
let plan = client.install_plan(&request)?;
let download = plan.download_size;
let disk = plan.disk_size;
let folder = plan.folder_name;
```

A plan loads manifests, so use it when Quark needs the exact size, and `info`
for the fast display path. `info` and `plan` return `Error::Unsupported` for a
product without a Windows build; use that instead of Quark's
`has_windows_content_builds` HTTP probe.

### 5.6 Install, progress and cancellation

```rust
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use gogdl_core::{DownloadProgress, ProgressSink};

struct QuarkProgress {
    shared: Arc<Mutex<crate::providers::runner::InstallProgress>>,
    cancel: Arc<AtomicBool>,
}

impl ProgressSink for QuarkProgress {
    fn on_progress(&self, event: DownloadProgress) {
        let mut progress = self.shared.lock().unwrap();
        progress.written = Some(event.downloaded);
        progress.total = Some(event.total);
        if event.total > 0 {
            progress.percent = Some((event.downloaded as f32 / event.total as f32) * 100.0);
        }
        progress.stage = match event.phase {
            gogdl_core::ProgressPhase::Planning => "Préparation",
            gogdl_core::ProgressPhase::Verifying => "Vérification",
            gogdl_core::ProgressPhase::Downloading => "Téléchargement",
            gogdl_core::ProgressPhase::Finishing => "Finalisation",
            gogdl_core::ProgressPhase::Done => "Terminé",
        }
        .to_string();
    }
}

fn cancel(cancel: &Arc<AtomicBool>) {
    cancel.store(true, Ordering::Relaxed);
}
```

`InstallRequest` maps directly from `GogAdapter::install_args`:

| Quark argument | `InstallRequest` field |
| --- | --- |
| `<ID>` | `product_id` |
| `--path <PARENT>` | `path` |
| `--platform windows` | `platform: Platform::Windows` |
| `--lang en-US` | `language` |
| `--skip-dlcs` | `dlcs: DlcSelection::default()` |
| `--with-dlcs` | `dlcs.mode = DlcMode::AllOwned` |
| `--build`, `--branch`, `--password` | same names |
| cancellation | `cancel: Some(flag)` |

Set `request.repair = true` for Quark's repair button. Leave `force = false` for
a normal update; set `force = true` only for the explicit "download everything
again" action.

The install keeps the official `.goggame-<id>.info` when the depot ships it,
and generates one for products without official metadata. Quark's
`existing_install_path` and `is_complete_install` keep working. There is no
global manifest to clear; delete `clear_gogdl_install_manifest` and its call
sites.

For an existing install created by old gogdl, run one `repair` (or a normal
`install`) with the same parent path. The planner verifies the files and writes
the state and `.info`; it does not redownload chunks that are already valid.

### 5.7 Cloud saves

```rust
use gogdl_core::{SaveAction, SaveForce, SaveMode, SaveSyncRequest};

let mut request = SaveSyncRequest::new(game_id, save_path, timestamp.unwrap_or(0) as f64);
request.mode = if direction.skip_upload() {
    SaveMode::DownloadOnly
} else {
    SaveMode::Sync
};
let report = client.save_sync(&request)?;

match report.action {
    SaveAction::Conflict => {
        return Err("Sauvegardes modifiées des deux côtés : choisis une version".to_string());
    }
    _ => {}
}
let next_timestamp = report.timestamp.round() as i64;
```

- `--force-upload` / `--force-download` map to `SaveForce::Upload` /
  `SaveForce::Download`.
- `report.notes` replaces the stderr summary; display it or translate it.
- No numeric-line heuristic. `report.timestamp` is the value to store.
- Conflict detection, deletions and the placeholder hash are in the core.
- `save_files` and `save_clear` replace `save list` / `save-clear`.

If Quark needs to show which files changed, `SaveSyncReport` has `uploaded`,
`downloaded`, `deleted_remote`, `deleted_local`, `local_files`, `cloud_files`
and `notes`.

### 5.8 Achievements

```rust
let list = client.achievements(game_id)?;
for item in &list.items {
    // item.key, item.name, item.description, item.unlocked, item.unlocked_at,
    // item.rarity (0-100), item.progress (0.0-1.0), item.hidden
}
let outcome = client.unlock_achievement(game_id, "ACH_WIN_THE_GAME")?;
```

This replaces `fetch_achievements`, `parse_achievements`, `unlock_achievement`
and `game_achievements` in `gog_library.rs`. Hidden locked achievements are
already filtered; `list.hidden` keeps the count Quark shows.

`AchievementList.total` counts returned visible rows, matching the GOG page.

### 5.9 Playtime

```rust
let total = client.playtime(game_id)?;          // seconds, minutes, sessions
let _ = client.post_playtime_session(game_id, start_epoch, elapsed_seconds)?;
```

This replaces `gog_playtime`, `gog_username`, `profile_playtime`,
`parse_profile_playtime`, `parse_sessions_seconds`, `playtime_session_payload`,
`post_playtime_session` and the ISO-8601 helper. A session under 60 seconds
returns `Ok(None)`.

Quark's `playtime.rs` can become a thin call into the core. The core reads both
the client-scoped and game-scoped session endpoints, then falls back to the
`matchedGameStats` JSON block on the public profile page.

### 5.10 Error mapping

Core errors are English and typed. Keep Quark's French user-facing messages by
matching variants:

```rust
use gogdl_core::Error;

fn message(error: &Error) -> String {
    match error {
        Error::Auth(_) => "Session GOG absente ou expirée".to_string(),
        Error::NotOwned(_) => "Ce compte ne possède pas ce jeu".to_string(),
        Error::Unsupported(reason) => format!("Jeu GOG non pris en charge : {reason}"),
        Error::DiskSpace { needed, available, .. } => format!(
            "Espace insuffisant : {needed} octets requis, {available} disponibles"
        ),
        Error::Cancelled => "Téléchargement annulé".to_string(),
        Error::Refused(reason) => format!("GOG a refusé l'opération : {reason}"),
        other => format!("Erreur GOG : {other}"),
    }
}
```

Do not parse the display string to make decisions. Use the variant.

---

## 6. File-by-file change list

| Quark file | Change |
| --- | --- |
| `Cargo.toml` | Add `gogdl-core` (path or pinned git tag) |
| `src/providers/gog.rs` | Keep argument builders during the transition; replace `run*` calls with core calls. Delete `has_windows_content_builds`, manifest helpers and `install_failure_hint` once errors are typed |
| `src/providers/tools.rs` | Short term: new repo/asset/ELF handling. Long term: remove the `Gogdl` variant entirely |
| `src/providers/gog_library.rs` | Delete token refresh, owned ids, products, achievements and playtime network code. Keep pure title/pack helpers if still useful |
| `src/providers/cloud_saves.rs` | Replace `sync_gog` and `classify_sync_output` GOG branch with `save_sync`; store `report.timestamp` |
| `src/providers/playtime.rs` | Replace network calls with `client.playtime` / `post_playtime_session` |
| `src/providers/runner.rs` | No change for the static-binary path. For in-process, keep `InstallProgress` and feed it from `ProgressSink` |
| `README.md` | Remove "gogdl needs python3"; document the static asset or the in-process core |
| Tests that assert `gogdl.pyz`, Python zipapp detection and Heroic URLs | Update to the new asset/repo, or delete with the managed tool |
| Packaging | Remove any `python3` runtime dependency that exists only for gogdl |

---

## 7. Rollout plan

### Phase 0 — release plumbing

- Build the static binary in CI.
- Publish `gogdl-quarked-linux-x86_64` and its `.sha256`.
- Add a contract test that runs `--version`, `--help`, `info` and `save-sync`
  against a fake server where possible.

### Phase 1 — static binary

- Point `ManagedToolId::Gogdl` at this repository.
- Drop the Python wrapper for GOG only.
- Run Quark's existing GOG tests and one real install.
- Update the README and packaging.

This phase is reversible: revert the tool entry to Heroic's zipapp.

### Phase 2 — shadow the core

- Add `gogdl-core` behind a feature flag.
- Use it for read-only calls: auth status, info/plan, library, achievements,
  playtime.
- Compare results with the subprocess path on a real account.
- Keep the CLI for install and save sync.

### Phase 3 — install and saves in-process

- Replace `run_install_streaming` with `install` and `ProgressSink`.
- Replace save sync and clear.
- Map conflicts to Quark's existing choice dialog.
- Remove the manifest cleanup.

### Phase 4 — remove the subprocess

- Delete `GogAdapter` command execution and the `Gogdl` managed tool.
- Remove the Python checks, zipapp tests and download code.
- Keep `gogdl` as a developer/debug CLI in this repository, not as a Quark
  runtime dependency.

### Phase 5 — cleanup

- Remove duplicated GOG endpoint constants and token structs.
- Remove the old Heroic URL from tests and docs.
- Keep one integration test for the auth-file layout, because users may move
  between Quark versions.

---

## 8. Install detection details

`gogdl-quarked` writes two files at the root of the install:

When the depot ships `goggame-<id>.info` or `.id`, the installer keeps the
official file unchanged. It writes a generated file only for a product that has
no official one:

```json
// generated goggame-1423049311.info
{
  "gameId": "1423049311",
  "rootGameId": "1423049311",
  "buildId": "5987654321",
  "versionName": "2.21",
  "installedLanguage": "en-US",
  "playTasks": [
    {
      "isPrimary": true,
      "type": "FileTask",
      "path": "bin/x64/Cyberpunk2077.exe",
      "workingDir": "bin/x64",
      "arguments": "",
      "category": "game"
    }
  ],
  "dlcs": []
}
```

A generated `.id` contains only `buildId` and `versionName`. Quark's
`find_info_file`, `required_play_task_paths` and `is_complete_gog_install`
accept this shape (single-component or nested paths under the install root,
primary file task with an `.exe`). If the generated primary task is wrong, the
official depot metadata has the authoritative task list.

The `.info` is written after all files and links are in place. A crash before
that point leaves no misleading "complete" install. Re-running the install
repairs it.

The install state is `<install>/.gogdl-quarked/state.json`. It records the build,
the file list and the support files. It is local to the install; there is no
cache keyed by product id shared between folders.

---

## 9. Save synchronization details

The core keeps gogdl's semantics, so existing Quark timestamps remain valid:

- A local file is compared by mtime with the previous `--ts`.
- A cloud object is compared by its last-modified time with the same timestamp.
- Both changed → `SaveAction::Conflict`, no writes.
- One side deleted and the other unchanged → deletion propagates.
- One side deleted and the other changed → conflict.
- Upload-only/download-only modes skip the other direction and never turn a
  skipped side into a deletion.
- Gzip is deterministic (`mtime=0`, OS byte 3), so the MD5 object name matches
  Python gogdl. This is what makes old cloud objects reusable.

Quark currently stores `timestamp: Option<i64>`. `SaveSyncReport.timestamp` is
`f64`; round it to the nearest second when storing. Do not store `0` when the
report is a no-op; keep the previous value, as Quark already does.

The core does not print a timestamp. The CLI prints it for gogdl compatibility.
In-process, read the field.

---

## 10. Testing the migration

### Unit and integration

- Core: `cargo test --workspace` uses fake auth, build, manifest and cloud
  servers. No GOG account is required.
- Quark: keep the existing argument tests during phase 1.
- Add a test that installs a fake depot into a temporary directory and asserts
  `.goggame-<id>.info` is present and parseable by Quark's `find_info_file`.
- Add a save test that starts with a gogdl-created gzip object and syncs it with
  the core; the object hash must match.

### Real-account smoke test

1. Sign in with a real account.
2. Install a small Windows game with `--skip-dlcs`.
3. Stop the download midway, run again, check that it resumes.
4. Run `verify`, then `repair`.
5. Play or create a save file, sync, restore it on a second machine or folder.
6. Create a conflict deliberately and check that Quark's dialog appears.
7. Unlock one achievement and confirm it on the GOG web page.
8. Publish a session longer than one minute and read the total back.

### Release checks

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --target x86_64-unknown-linux-musl
dist/gogdl-quarked-linux-x86_64 --version
```

---

## 11. API stability

- Pin a tag in Quark. The crate follows semver.
- Public additions in a minor release are allowed; breaking changes need a
  major release.
- The CLI contract is intentionally frozen for the commands in section 3.
- If Quark needs a new field, prefer adding it to a report struct over changing
  an existing field's meaning.

---

## 12. What not to do

- **Do not keep the Python zipapp as a fallback forever.** It keeps the runtime
  dependency and the duplicated version checks alive.
- **Do not parse `Display` strings.** Match `Error` variants.
- **Do not call the blocking core on the GTK main thread.** Use Quark's worker
  thread.
- **Do not write the auth file from two processes at once.** The core uses an
  atomic rename and a process-local lock; last writer wins. In-process Quark
  removes this risk.
- **Do not use the global gogdl manifest cache.** It is the source of the stale
  install bug; the core does not need it.

---

## 13. Migration checklist

- [ ] Static binary published with a matching tag and checksum.
- [ ] `ManagedToolId::Gogdl` points at `Matheotaku4/gogdl-quarked` (phase 1).
- [ ] Python wrapper and zipapp validation removed for GOG.
- [ ] `--version` contract test passes.
- [ ] `info`, `download` and `save-sync` contract tests pass.
- [ ] `gogdl-core` added and pinned (phase 2).
- [ ] Auth status, library, info, achievements and playtime use the core.
- [ ] Install uses `ProgressSink` and the cancellation flag.
- [ ] Save sync uses `SaveSyncReport` and no longer scans text.
- [ ] `clear_gogdl_install_manifest` and its call sites removed.
- [ ] Duplicate GOG token/API code removed from `gog_library.rs`.
- [ ] Python no longer required in packaging or README.
- [ ] Real-account smoke test: install, resume, verify, repair, save conflict,
  achievement, playtime.
