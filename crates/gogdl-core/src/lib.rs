//! `gogdl-core` is a Rust client for GOG on Linux.
//!
//! It downloads Windows game builds, synchronizes GOG cloud saves, reads and
//! unlocks achievements, reads and publishes playtime, and lists the owned
//! library. The crate is blocking, has no runtime dependency and does not
//! launch games.
//!
//! # Quick start
//!
//! ```no_run
//! use gogdl_core::{GogClient, GogOptions};
//!
//! # fn main() -> Result<(), gogdl_core::Error> {
//! let client = GogClient::with_options(GogOptions::default())?;
//! println!("Sign in at {}", GogClient::login_url());
//! if let Some(user_id) = client.auth_status()?.user_id {
//!     println!("Signed in as {user_id}");
//!     for game in client.library()? {
//!         println!("{}: {}", game.id, game.title);
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! The library is Linux-only: paths, symlinks, executable bits and free-space
//! checks use Unix APIs.

pub mod achievements;
pub mod auth;
pub mod client;
pub mod clock;
pub mod disk;
pub mod download;
pub mod error;
pub mod library;
pub mod models;
pub mod paths;
pub mod playtime;
pub mod saves;
pub mod test_endpoints;

mod http;

pub use achievements::{Achievement, AchievementList, AchievementUnlock, UnlockOutcome};
pub use auth::{AuthStatus, Credentials, CLIENT_ID};
pub use client::{default_auth_path, Endpoints, GogClient, GogOptions, Platform};
pub use download::{
    Chunk, DlcInfo, DlcMode, DlcSelection, DownloadProgress, GameInfo, InfoRequest, InstallPlan,
    InstallReport, InstallRequest, NoopProgress, PlannedFile, PlannedLink, ProgressPhase,
    ProgressSink, SizeEntry, VerifyReport,
};
pub use error::{Error, Result};
pub use models::LibraryGame;
pub use models::{Build, BuildMeta, BuildsResponse};
pub use playtime::{PlaytimeReport, PlaytimeSession};
pub use saves::{CloudSaveFile, SaveAction, SaveForce, SaveMode, SaveSyncReport, SaveSyncRequest};
