//! `gogdl` CLI: a gogdl-compatible interface for gogdl-core.

use clap::{ArgAction, Args, CommandFactory, Parser, Subcommand};
use gogdl_core::{
    DlcMode, DlcSelection, DownloadProgress, Error, GogClient, GogOptions, InfoRequest,
    InstallRequest, Platform, ProgressPhase, ProgressSink, Result, SaveForce, SaveMode,
    SaveSyncRequest,
};
use std::io::Write;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "gogdl",
    version,
    about = "GOG client for Linux, part of the Quark ecosystem",
    long_about = "Download Windows GOG games, synchronize cloud saves, read and unlock \
                  achievements, publish playtime and list the owned library. Linux x86_64 only.",
    after_help = "Environment:\n  GOGDL_QUARKED_AUTH           Session file when --auth-config-path is absent.\n  GOGDL_QUARKED_TEST_ENDPOINTS Test only: JSON file of loopback endpoint overrides.",
    disable_version_flag = true,
    arg_required_else_help = false
)]
struct Cli {
    /// Path to the gogdl-compatible auth JSON file.
    #[arg(long = "auth-config-path", value_name = "PATH", global = true)]
    auth_config_path: Option<PathBuf>,

    /// Emit JSON instead of human-readable tables where a command supports both.
    #[arg(long, global = true)]
    json: bool,

    /// Suppress informational messages on stderr.
    #[arg(short = 'q', long, global = true)]
    quiet: bool,

    /// Print the bare semantic version, as gogdl does.
    #[arg(short = 'v', long = "version", global = true, action = ArgAction::SetTrue)]
    version: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Manage the GOG session.
    Auth(AuthArgs),
    /// List owned GOG games as JSON or a table.
    Library,
    /// Show download size, DLCs and folder for a build.
    Info(InfoArgs),
    /// Download or update a Windows build.
    Download(DownloadArgs),
    /// Verify and repair an installed build.
    Repair(DownloadArgs),
    /// Check an install without writing anything.
    Verify(DownloadArgs),
    /// List, synchronize or clear cloud saves.
    Save {
        #[command(subcommand)]
        command: SaveCommand,
    },
    /// gogdl-compatible cloud save sync.
    #[command(name = "save-sync")]
    SaveSync(SaveSyncArgs),
    /// gogdl-compatible cloud save clear.
    #[command(name = "save-clear")]
    SaveClear(SaveClearArgs),
    /// List or unlock GOG achievements.
    Achievements(AchievementsArgs),
    /// Read playtime or publish a finished session.
    Playtime(PlaytimeArgs),
}

#[derive(Subcommand)]
enum SaveCommand {
    /// List cloud save objects.
    List(SaveListArgs),
    /// Synchronize a local save folder.
    Sync(SaveSyncArgs),
    /// Delete cloud save objects.
    Clear(SaveClearArgs),
}

#[derive(Args)]
struct AuthArgs {
    /// Authorization code from the GOG browser page.
    #[arg(long)]
    code: Option<String>,

    /// Print the authorization URL and exit.
    #[arg(long)]
    url: bool,

    /// Print the current session status.
    #[arg(long)]
    status: bool,

    /// Remove the stored session.
    #[arg(long)]
    logout: bool,
}

#[derive(Args)]
struct InfoArgs {
    /// GOG product id.
    id: String,

    /// Target platform. Only windows is supported.
    #[arg(long, alias = "os", default_value = "windows")]
    platform: String,

    /// Game language.
    #[arg(short = 'l', long, default_value = "en-US")]
    lang: String,

    /// Explicit build id.
    #[arg(short = 'b', long)]
    build: Option<String>,

    /// Build branch.
    #[arg(long)]
    branch: Option<String>,

    /// Password for a protected branch.
    #[arg(long)]
    password: Option<String>,
}

#[derive(Args, Clone)]
struct DownloadArgs {
    /// GOG product id.
    id: String,

    /// Parent destination. The game folder published by GOG is appended.
    #[arg(short = 'p', long)]
    path: PathBuf,

    /// Target platform. Only windows is supported.
    #[arg(long, alias = "os", default_value = "windows")]
    platform: String,

    /// Game language.
    #[arg(short = 'l', long, default_value = "en-US")]
    lang: String,

    /// Explicit build id.
    #[arg(short = 'b', long)]
    build: Option<String>,

    /// Build branch.
    #[arg(long)]
    branch: Option<String>,

    /// Password for a protected branch.
    #[arg(long)]
    password: Option<String>,

    /// Include every owned DLC.
    #[arg(long, conflicts_with_all = ["skip_dlcs", "dlcs"])]
    with_dlcs: bool,

    /// Download the base game only. This is the default.
    #[arg(long, conflicts_with_all = ["with_dlcs", "dlcs"])]
    skip_dlcs: bool,

    /// Comma-separated DLC product ids.
    #[arg(long)]
    dlcs: Option<String>,

    /// Leave out the base game depots.
    #[arg(long)]
    dlc_only: bool,

    /// Support folder. Defaults to <install>/gog-support.
    #[arg(long)]
    support: Option<PathBuf>,

    /// Parallel chunk workers. 0 uses the CPU count.
    #[arg(long = "max-workers", alias = "workers", default_value_t = 0)]
    workers: usize,

    /// Compute the plan and print it without downloading.
    #[arg(long)]
    dry_run: bool,

    /// Ignore existing files and download every chunk again.
    #[arg(long)]
    force: bool,
}

#[derive(Args)]
struct SaveSyncArgs {
    /// Local save folder.
    path: PathBuf,

    /// GOG product id.
    id: String,

    /// Timestamp of the previous sync, in Unix seconds.
    #[arg(long = "ts", default_value_t = 0.0)]
    timestamp: f64,

    /// Cloud save directory.
    #[arg(long = "name", default_value = "__default")]
    dir_name: String,

    /// Target platform.
    #[arg(long = "os", alias = "platform", default_value = "windows")]
    platform: String,

    /// Never upload.
    #[arg(long, conflicts_with = "skip_download")]
    skip_upload: bool,

    /// Never download.
    #[arg(long)]
    skip_download: bool,

    /// Upload every local file.
    #[arg(long, conflicts_with_all = ["force_download", "skip_upload", "skip_download"])]
    force_upload: bool,

    /// Download every cloud file.
    #[arg(long, conflicts_with_all = ["force_upload", "skip_upload", "skip_download"])]
    force_download: bool,
}

#[derive(Args)]
struct SaveClearArgs {
    /// Local save folder, kept for gogdl compatibility.
    path: PathBuf,

    /// GOG product id.
    id: String,

    /// Cloud save directory.
    #[arg(long = "name", default_value = "__default")]
    dir_name: String,

    /// Target platform.
    #[arg(long = "os", alias = "platform", default_value = "windows")]
    platform: String,
}

#[derive(Args)]
struct SaveListArgs {
    /// GOG product id.
    id: String,

    /// Cloud save directory.
    #[arg(long = "name", default_value = "__default")]
    dir_name: String,

    /// Target platform.
    #[arg(long = "os", alias = "platform", default_value = "windows")]
    platform: String,
}

#[derive(Args)]
struct AchievementsArgs {
    /// GOG product id.
    id: String,

    /// Unlock a key, name or numeric id.
    #[arg(long)]
    unlock: Option<String>,
}

#[derive(Args)]
struct PlaytimeArgs {
    /// GOG product id.
    id: String,

    /// Publish a finished session.
    #[arg(long)]
    post: bool,

    /// Session start, Unix seconds. Defaults to now - seconds.
    #[arg(long)]
    start: Option<i64>,

    /// Session length in seconds.
    #[arg(long, default_value_t = 0)]
    seconds: u64,
}

struct CliProgress {
    quiet: bool,
    json: bool,
    last: Mutex<Instant>,
    verifying: Mutex<bool>,
}

impl CliProgress {
    fn new(quiet: bool, json: bool) -> Self {
        Self {
            quiet,
            json,
            last: Mutex::new(Instant::now() - Duration::from_secs(2)),
            verifying: Mutex::new(false),
        }
    }
}

impl ProgressSink for CliProgress {
    fn on_progress(&self, progress: DownloadProgress) {
        if self.json {
            return;
        }
        let mut stdout = std::io::stdout().lock();
        match progress.phase {
            ProgressPhase::Planning => {
                if !self.quiet {
                    eprintln!("[INFO] Planning download");
                }
            }
            ProgressPhase::Verifying => {
                let mut printed = self
                    .verifying
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if !*printed {
                    *printed = true;
                    let _ = writeln!(stdout, "Verifying local files");
                }
            }
            ProgressPhase::Downloading => {
                let mut last = self
                    .last
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if last.elapsed() < Duration::from_millis(500)
                    && progress.downloaded < progress.total
                {
                    return;
                }
                *last = Instant::now();
                let percent = if progress.total > 0 {
                    (progress.downloaded as f64 / progress.total as f64 * 100.0).min(100.0)
                } else {
                    0.0
                };
                let done = progress.downloaded as f64 / 1024.0 / 1024.0 / 1024.0;
                let total = progress.total as f64 / 1024.0 / 1024.0 / 1024.0;
                let _ = writeln!(stdout, "Progress: {percent:.2}% ({done:.2}/{total:.2} GiB)");
                let _ = stdout.flush();
            }
            ProgressPhase::Finishing => {
                if !self.quiet {
                    eprintln!("[INFO] Writing links and install metadata");
                }
            }
            ProgressPhase::Done => {
                let done = progress.downloaded as f64 / 1024.0 / 1024.0 / 1024.0;
                let total = progress.total as f64 / 1024.0 / 1024.0 / 1024.0;
                let _ = writeln!(stdout, "Progress: 100.00% ({done:.2}/{total:.2} GiB)");
                let _ = stdout.flush();
            }
        }
    }

    fn on_message(&self, message: &str) {
        if !self.quiet && !self.json {
            eprintln!("[INFO] {message}");
        }
    }
}

fn main() {
    let cli = Cli::parse();
    if cli.version {
        // gogdl prints a bare version, and Quark compares that exact token
        // with the release tag of the managed tool.
        println!("{}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if cli.command.is_none() {
        let _ = Cli::command().print_help();
        println!();
        return;
    }
    let mut options = GogOptions::default();
    if let Some(path) = &cli.auth_config_path {
        options.auth_path = path.clone();
    }
    // Test endpoints are validated before any client is built, so an invalid
    // override exits with code 2 and never reads a token or sends a request.
    if let Err(error) = gogdl_core::test_endpoints::apply_to_options(&mut options) {
        eprintln!("error: {error}");
        std::process::exit(2);
    }
    if let Err(error) = run(cli, options) {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn run(mut cli: Cli, options: GogOptions) -> Result<()> {
    let Some(command) = cli.command.take() else {
        return Ok(());
    };
    let client = GogClient::with_options(options)?;
    match command {
        Command::Auth(args) => auth(&client, &cli, args),
        Command::Library => library(&client, &cli),
        Command::Info(args) => info(&client, args),
        Command::Download(args) => download(&client, &cli, args, false),
        Command::Repair(args) => download(&client, &cli, args, true),
        Command::Verify(args) => verify(&client, &cli, args),
        Command::Save { command } => match command {
            SaveCommand::List(args) => save_list(&client, &cli, args),
            SaveCommand::Sync(args) => save_sync(&client, &cli, args),
            SaveCommand::Clear(args) => save_clear(&client, &cli, args),
        },
        Command::SaveSync(args) => save_sync(&client, &cli, args),
        Command::SaveClear(args) => save_clear(&client, &cli, args),
        Command::Achievements(args) => achievements(&client, &cli, args),
        Command::Playtime(args) => playtime(&client, &cli, args),
    }
}

fn auth(client: &GogClient, cli: &Cli, args: AuthArgs) -> Result<()> {
    if args.logout {
        client.logout()?;
    }
    if let Some(code) = args.code {
        let credentials = client.login(&code)?;
        if cli.json {
            print_json(&serde_json::json!({
                "ok": true,
                "user_id": credentials.user_id,
                "expires_in": credentials.expires_in
            }))?;
        } else {
            println!("Signed in to GOG");
            if !credentials.user_id.is_empty() {
                println!("Account: {}", credentials.user_id);
            }
        }
        return Ok(());
    }
    if args.url {
        println!("{}", GogClient::login_url());
        return Ok(());
    }
    let status = client.auth_status()?;
    if cli.json || args.status {
        print_json(&serde_json::json!({
            "logged_in": status.logged_in,
            "user_id": status.user_id,
            "expires_at": status.expires_at,
            "expired": status.expired,
            "auth_path": status.auth_path,
            "sign_in_url": GogClient::login_url()
        }))?;
        return Ok(());
    }
    if status.logged_in {
        println!(
            "GOG account: {}",
            status.user_id.as_deref().unwrap_or("unknown")
        );
        println!("Auth file: {}", status.auth_path.display());
        if status.expired {
            println!("Session expired; it will be refreshed on the next request.");
        }
    } else {
        println!("Not signed in.");
        println!("Auth file: {}", status.auth_path.display());
        println!("Open: {}", GogClient::login_url());
    }
    Ok(())
}

fn library(client: &GogClient, cli: &Cli) -> Result<()> {
    let games = client.library()?;
    if cli.json {
        print_json(&games)?;
    } else {
        println!("{:<12}  {:<8}  TITLE", "ID", "TYPE");
        for game in games {
            println!("{:<12}  {:<8}  {}", game.id, game.game_type, game.title);
        }
    }
    Ok(())
}

fn info(client: &GogClient, args: InfoArgs) -> Result<()> {
    let request = InfoRequest {
        product_id: args.id,
        platform: parse_platform(&args.platform)?,
        language: args.lang,
        build_id: args.build,
        branch: args.branch,
        branch_password: args.password,
    };
    print_json(&client.game_info(&request)?)
}

fn download(client: &GogClient, cli: &Cli, args: DownloadArgs, repair: bool) -> Result<()> {
    let dry_run = args.dry_run;
    let mut install = install_request(args)?;
    if dry_run {
        let plan = client.install_plan(&install)?;
        print_json(&serde_json::json!({
            "product_id": plan.product_id,
            "build_id": plan.build_id,
            "version_name": plan.version_name,
            "folder_name": plan.folder_name,
            "install_dir": plan.install_dir,
            "support_dir": plan.support_dir,
            "files": plan.files.len(),
            "dirs": plan.dirs.len(),
            "links": plan.links.len(),
            "download_size": plan.download_size,
            "disk_size": plan.disk_size,
            "languages": plan.languages,
            "dlcs": plan.dlcs.iter().map(|dlc| dlc.id.clone()).collect::<Vec<_>>()
        }))?;
        return Ok(());
    }
    install.repair = repair;
    let progress = CliProgress::new(cli.quiet, cli.json);
    let report = client.install(&install, &progress)?;
    if cli.json {
        print_json(&report)?;
    } else {
        eprintln!(
            "[INFO] Installed build {} in {} ({} files, {:.2} MiB downloaded)",
            report.build_id,
            report.install_dir.display(),
            report.files_total,
            report.bytes_downloaded as f64 / 1024.0 / 1024.0
        );
    }
    Ok(())
}

fn verify(client: &GogClient, cli: &Cli, args: DownloadArgs) -> Result<()> {
    let mut request = install_request(args)?;
    request.repair = true;
    let report = client.verify_install(&request)?;
    if cli.json {
        print_json(&report)?;
    } else {
        println!("Product: {}", report.product_id);
        println!("Build: {}", report.build_id);
        println!(
            "Files: {} total, {} valid",
            report.files_total, report.files_ok
        );
        println!(
            "Missing: {}, corrupt: {}, repair download: {:.2} MiB",
            report.files_missing,
            report.files_corrupt,
            report.bytes_missing as f64 / 1024.0 / 1024.0
        );
        for path in &report.invalid_files {
            println!("  {path}");
        }
        for path in &report.invalid_links {
            println!("  link: {path}");
        }
    }
    if report.files_missing > 0 || report.files_corrupt > 0 || !report.invalid_links.is_empty() {
        return Err(Error::Invalid(format!(
            "verification failed: {} missing, {} corrupt, {} invalid links",
            report.files_missing,
            report.files_corrupt,
            report.invalid_links.len()
        )));
    }
    Ok(())
}

fn install_request(args: DownloadArgs) -> Result<InstallRequest> {
    let platform = parse_platform(&args.platform)?;
    let dlcs = if let Some(list) = &args.dlcs {
        let ids = list
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return Err(Error::Invalid("--dlcs is empty".to_string()));
        }
        DlcSelection {
            mode: DlcMode::Specific(ids),
            only: args.dlc_only,
        }
    } else if args.with_dlcs {
        DlcSelection {
            mode: DlcMode::AllOwned,
            only: args.dlc_only,
        }
    } else {
        if args.dlc_only {
            return Err(Error::Invalid(
                "--dlc-only needs --with-dlcs or --dlcs".to_string(),
            ));
        }
        DlcSelection::default()
    };
    Ok(InstallRequest {
        product_id: args.id,
        path: args.path,
        platform,
        language: args.lang,
        build_id: args.build,
        branch: args.branch,
        branch_password: args.password,
        dlcs,
        support_path: args.support,
        workers: args.workers,
        repair: false,
        force: args.force,
        cancel: None,
    })
}

fn save_sync(client: &GogClient, cli: &Cli, args: SaveSyncArgs) -> Result<()> {
    let mode = if args.skip_upload {
        SaveMode::DownloadOnly
    } else if args.skip_download {
        SaveMode::UploadOnly
    } else {
        SaveMode::Sync
    };
    let force = if args.force_upload {
        SaveForce::Upload
    } else if args.force_download {
        SaveForce::Download
    } else {
        SaveForce::None
    };
    let request = SaveSyncRequest {
        product_id: args.id,
        path: args.path,
        platform: parse_platform(&args.platform)?,
        dir_name: args.dir_name,
        timestamp: args.timestamp,
        mode,
        force,
    };
    let report = client.save_sync(&request)?;
    if cli.json {
        print_json(&report)?;
    } else {
        if !cli.quiet {
            for note in &report.notes {
                eprintln!("[INFO] {note}");
            }
        }
        // gogdl prints the new timestamp as the last stdout line. Quark stores
        // it and passes it back as --ts on the next sync.
        println!("{:.3}", report.timestamp);
    }
    Ok(())
}

fn save_clear(client: &GogClient, cli: &Cli, args: SaveClearArgs) -> Result<()> {
    let _ = args.path;
    let deleted = client.save_clear(&args.id, parse_platform(&args.platform)?, &args.dir_name)?;
    if cli.json {
        print_json(&serde_json::json!({"deleted": deleted}))?;
    } else {
        println!("Deleted {deleted} cloud save file(s)");
    }
    Ok(())
}

fn save_list(client: &GogClient, cli: &Cli, args: SaveListArgs) -> Result<()> {
    let files = client.save_files(&args.id, parse_platform(&args.platform)?, &args.dir_name)?;
    if cli.json {
        print_json(&files)?;
    } else {
        for file in files {
            println!("{:>12}  {}  {}", file.size, file.last_modified, file.name);
        }
    }
    Ok(())
}

fn achievements(client: &GogClient, cli: &Cli, args: AchievementsArgs) -> Result<()> {
    if let Some(query) = args.unlock {
        let outcome = client.unlock_achievement(&args.id, &query)?;
        if cli.json {
            print_json(&outcome)?;
        } else {
            match outcome {
                gogdl_core::UnlockOutcome::Unlocked { name, .. } => {
                    println!("Unlocked: {name}");
                }
                gogdl_core::UnlockOutcome::AlreadyUnlocked { name, .. } => {
                    println!("Already unlocked: {name}");
                }
            }
        }
        return Ok(());
    }
    let list = client.achievements(&args.id)?;
    if cli.json {
        print_json(&list)?;
    } else {
        println!("{}/{} unlocked", list.unlocked, list.total);
        for achievement in list.items {
            let mark = if achievement.unlocked { "[x]" } else { "[ ]" };
            println!(
                "{mark} {:<10} {}{}",
                achievement.id,
                achievement.name,
                achievement
                    .rarity
                    .map(|rarity| format!(" ({rarity:.1}%)"))
                    .unwrap_or_default()
            );
        }
    }
    Ok(())
}

fn playtime(client: &GogClient, cli: &Cli, args: PlaytimeArgs) -> Result<()> {
    if args.post {
        let start = args
            .start
            .unwrap_or_else(|| gogdl_core::clock::now_epoch().saturating_sub(args.seconds as i64));
        let session = client.post_playtime_session(&args.id, start, args.seconds)?;
        if cli.json {
            print_json(&session)?;
        } else if let Some(session) = session {
            println!(
                "Published {} minute(s) from session {}",
                session.minutes, session.session_date
            );
        } else {
            println!("Session shorter than one minute; nothing published");
        }
        return Ok(());
    }
    let report = client.playtime(&args.id)?;
    if cli.json {
        print_json(&report)?;
    } else {
        println!(
            "{} minutes ({} seconds, {} sessions)",
            report.minutes, report.seconds, report.sessions
        );
    }
    Ok(())
}

fn parse_platform(value: &str) -> Result<Platform> {
    Platform::from_str(value)
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}
