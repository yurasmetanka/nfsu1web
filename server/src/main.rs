mod config;
mod handlers;
mod lan;
mod lobby_thread;
mod manifest;
mod online;
mod paths;
mod ratings;
mod store;
mod api;
mod reporter;
mod throttle;

use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use axum::routing::get;
use axum::Router;
use clap::Parser;
use handlers::{handle, AppState};
use lan::LanSwitch;

#[derive(Parser, Debug)]
#[command(
    name = "nfsu1-server",
    about = "Serve the NFSU1 browser build and game data"
)]
struct Args {
    /// Built web dist directory
    #[arg(long, default_value = "work/upstream/nfsu2-web/web/dist")]
    dist: PathBuf,

    /// Private NFSU1 wasm module
    #[arg(long, default_value = "work/upstream/nfsu2-web/out/web/nfsu1.wasm")]
    wasm: PathBuf,

    /// NFSU1 module metadata JSON
    #[arg(long, default_value = "work/upstream/nfsu2-web/out/web/nfsu1.json")]
    metadata: PathBuf,

    /// Private game data directory (must include a real Speed.exe, no symlinks)
    #[arg(long, default_value = "work/data")]
    data: PathBuf,

    /// Prepared HD fonts directory from prepare_hd_fonts.py
    #[arg(long)]
    hd_fonts: Option<PathBuf>,

    /// Prepared stock car-table overlay from prepare_online_data.py
    #[arg(long)]
    online_data: Option<PathBuf>,

    /// HTTPS release prefix for direct module and game-data downloads
    #[arg(long)]
    asset_base: Option<String>,

    /// Export validated remote runtime metadata without starting the server
    #[arg(long, requires = "asset_base", conflicts_with = "remote_runtime")]
    export_runtime: Option<PathBuf>,

    /// Serve an exported runtime descriptor without local Wasm or game data
    #[arg(long, conflicts_with_all = ["export_runtime", "asset_base", "hd_fonts", "online_data", "wasm", "metadata", "data"])]
    remote_runtime: Option<PathBuf>,

    /// Bind address. Loopback by default.
    #[arg(long, default_value = "127.0.0.1")]
    host: String,

    /// HTTP port (defaults to the PORT environment variable)
    #[arg(long)]
    port: Option<u16>,

    /// Allow non-loopback bind
    #[arg(long)]
    public: bool,

    /// Maximum connected players (virtual LAN supports up to 2045)
    #[arg(long, default_value_t = 512, value_parser = clap::value_parser!(u16).range(1..=2045))]
    max_players: u16,

    /// Persistent online database (or NFSU1_DB environment variable)
    #[arg(long, default_value = "work/online.sqlite")]
    database: PathBuf,

    /// Validate inputs without binding a port
    #[arg(long)]
    check: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    let mut args = Args::parse();
    if let Ok(port) = env::var("PORT") {
        if args.port.is_none() {
            match port.parse::<u16>() {
                Ok(p) => args.port = Some(p),
                Err(_) => {
                    eprintln!("error: PORT must be an integer");
                    return ExitCode::from(1);
                }
            }
        }
    }
    if env::var("NFSU1_PUBLIC").ok().as_deref() == Some("1") {
        args.public = true;
    }
    if let Ok(host) = env::var("NFSU1_HOST") {
        args.host = host;
    }
    let port = args.port.unwrap_or(8765);

    let loopback = matches!(args.host.as_str(), "127.0.0.1" | "::1" | "localhost");
    if !loopback && !args.public {
        eprintln!("error: only loopback hosts are allowed without --public (or NFSU1_PUBLIC=1)");
        return ExitCode::from(1);
    }

    // Relative paths resolve from the process cwd (start.sh cds to the repo root).
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let dist = resolve_path(&cwd, &args.dist);
    let wasm = resolve_path(&cwd, &args.wasm);
    let metadata = resolve_path(&cwd, &args.metadata);
    let data = resolve_path(&cwd, &args.data);
    let hd_fonts = args.hd_fonts.map(|p| resolve_path(&cwd, &p));
    let online_data = args.online_data.map(|p| resolve_path(&cwd, &p));

    let loaded = if let Some(descriptor) = args.remote_runtime.as_ref() {
        config::Config::load_remote(dist, &resolve_path(&cwd, descriptor))
    } else {
        config::Config::load(
            dist,
            wasm,
            metadata,
            data,
            hd_fonts,
            online_data,
            args.asset_base,
            /* strict_data */ args.check || args.export_runtime.is_some() || !args.public,
        )
    };
    let config = match loaded {
        Ok(c) => c,
        Err(err) => {
            for line in err.lines() {
                eprintln!("error: {line}");
            }
            return ExitCode::from(1);
        }
    };

    if let Some(destination) = args.export_runtime {
        let destination = resolve_path(&cwd, &destination);
        if let Err(error) = config.export_runtime(&destination) {
            eprintln!("error: {error}");
            return ExitCode::from(1);
        }
        println!("Exported remote runtime: {}", destination.display());
        return ExitCode::SUCCESS;
    }

    if args.check {
        println!("Server inputs are ready.");
        return ExitCode::SUCCESS;
    }

    let local = config.local_assets();
    let fonts = local.is_some_and(|assets| !assets.font_files.is_empty());
    let online_data = local.is_some_and(|assets| !assets.online_files.is_empty());
    let remote = local.is_none();
    let database = env::var_os("NFSU1_DB").map(PathBuf::from).unwrap_or(args.database);
    let store = match store::Store::open(&resolve_path(&cwd, &database)) {
        Ok(store) => Arc::new(store),
        Err(error) => {
            eprintln!("error: cannot open online database: {error}");
            return ExitCode::FAILURE;
        }
    };
    let admin_token = match load_admin_token() {
        Ok(token) => token,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    if admin_token.is_none() {
        println!("Online administration disabled (set NFSU1_ADMIN_TOKEN to enable /admin).");
    }
    if let Err(error) =
        throttle::configure_client_ip_header(env::var("NFSU1_CLIENT_IP_HEADER").ok().as_deref())
    {
        eprintln!("error: {error}");
        return ExitCode::FAILURE;
    }
    let lan = LanSwitch::persistent(usize::from(args.max_players), store.clone());
    let state = AppState {
        config: Arc::new(config),
        lan: lan.clone(),
        store,
        admin_token: Arc::new(admin_token),
    };
    let app = Router::new()
        .merge(api::router())
        .route("/lan", get(lan::lan_ws))
        .route("/players", get(lan::players).head(lan::players))
        .fallback(get(handle).head(handle))
        .with_state(state);

    let addr: SocketAddr = match format!("{}:{}", args.host, port).parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: invalid bind address: {e}");
            return ExitCode::from(1);
        }
    };

    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            eprintln!(
                "error: {addr} is already in use. If the game server is already running, open \
                 http://{}/. Stop that server before restarting with different options; \
                 keep the same address to retain your profile.",
                display_url(&args.host, port)
            );
            return ExitCode::from(1);
        }
        Err(e) => {
            eprintln!("error: cannot start server on {addr}: {e}");
            return ExitCode::from(1);
        }
    };

    let bound = listener.local_addr().unwrap_or(addr);
    println!(
        "Serving NFSU1 build at http://{}/ (Ctrl-C to stop)",
        display_url(&bound.ip().to_string(), bound.port())
    );
    if remote {
        println!("Game assets are served from the remote runtime release.");
    } else if fonts {
        println!("HD fonts enabled (local overlay; gauges unchanged).");
    } else {
        println!("Font assets: stock (no --hd-fonts overlay selected).");
    }
    if online_data {
        println!("Online car data: stock table restored in a local overlay.");
    }

    if let Err(e) = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await {
        eprintln!("error: server failed: {e}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

fn resolve_path(repo: &std::path::Path, path: &std::path::Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        repo.join(path)
    }
}

fn display_url(host: &str, port: u16) -> String {
    let host = if host == "0.0.0.0" || host == "::" {
        "127.0.0.1"
    } else {
        host
    };
    format!("{host}:{port}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_flags_require_an_unambiguous_asset_source() {
        assert!(
            Args::try_parse_from(["server", "--remote-runtime", "runtime.json", "--check"]).is_ok()
        );
        assert!(Args::try_parse_from([
            "server",
            "--remote-runtime",
            "runtime.json",
            "--wasm",
            "local.wasm"
        ])
        .is_err());
        assert!(Args::try_parse_from(["server", "--export-runtime", "runtime.json"]).is_err());
        assert!(Args::try_parse_from([
            "server",
            "--export-runtime",
            "runtime.json",
            "--asset-base",
            "https://assets.example/release/"
        ])
        .is_ok());
    }
}

/// Admin token from `NFSU1_ADMIN_TOKEN`. Unset or empty disables `/admin`; a
/// configured but weak token is a startup error rather than silently accepted.
fn load_admin_token() -> Result<Option<String>, String> {
    const MIN_ADMIN_TOKEN: usize = 32;
    let token = env::var("NFSU1_ADMIN_TOKEN").unwrap_or_default();
    if token.is_empty() {
        return Ok(None);
    }
    if token.len() < MIN_ADMIN_TOKEN
        || token.len() > 256
        || !token.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(format!(
            "NFSU1_ADMIN_TOKEN must be {MIN_ADMIN_TOKEN}-256 printable ASCII characters without spaces"
        ));
    }
    Ok(Some(token))
}
