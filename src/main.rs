//! Tunnel - IPv6 reverse tunnel for VPN inbounds (TCP and UDP), written in
//! Rust with Tokio. `tunnel` with no arguments opens the interactive menu.

mod admin;
mod commands;
mod config;
mod entry;
mod logger;
mod menu;
mod mux;
mod protocol;
mod relay;
mod service;
mod tune;
mod util;
mod ws;

use clap::{Args, Parser, Subcommand};

use crate::config::Config;

#[derive(Parser, Debug)]
#[command(
    name = "tunnel",
    version,
    about = "Tunnel - IPv6 reverse tunnel for VPN inbounds (TCP and UDP)"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Configure this server (Iran entry or foreign panel)
    Setup(SetupArgs),
    /// Run the tunnel service (used by systemd: tunnel run)
    Run,
    /// Print the pairing code (Iran server)
    Pair,
    /// Apply a pairing code (foreign server)
    Connect(ConnectArgs),
    /// Add a tunnel (one panel inbound)
    New(NewArgs),
    /// Edit a tunnel
    Edit(EditArgs),
    /// Delete a tunnel
    Delete(DeleteArgs),
    /// List tunnels
    List(ListArgs),
    /// Show service state and tunnel health
    Status(StatusArgs),
    /// Start the tunnel service
    Start,
    /// Stop the tunnel service
    Stop,
    /// Restart the tunnel service
    Restart,
    /// Start the tunnel service at boot
    Enable,
    /// Do not start the tunnel service at boot
    Disable,
    /// Show the tunnel log
    Logs(LogsArgs),
    /// Network tuning (BBR, sysctl, MTU)
    Tune(TuneArgs),
    /// Change tunnel settings
    Setting(SettingArgs),
    /// Update from GitHub
    Update(UpdateArgs),
    /// Remove Tunnel completely
    Uninstall(UninstallArgs),
}

#[derive(Args, Debug, Clone)]
pub struct SetupArgs {
    /// Server role: iran (entry) or foreign (panel)
    #[arg(long)]
    pub role: Option<String>,
    /// Pairing code from the Iran server (foreign)
    #[arg(long)]
    pub pair: Option<String>,
    /// IPv6 address of the Iran server (foreign)
    #[arg(long)]
    pub server: Option<String>,
    /// Tunnel port of the Iran server (foreign)
    #[arg(long)]
    pub port: Option<u16>,
    /// Auth token (foreign)
    #[arg(long)]
    pub token: Option<String>,
    /// Public IPv6 address (Iran)
    #[arg(long)]
    pub public_addr: Option<String>,
    /// Tunnel port (default 7000)
    #[arg(long)]
    pub tunnel_port: Option<u16>,
    /// Address to listen on (Iran, default "::")
    #[arg(long)]
    pub bind_addr: Option<String>,
    /// Do not install or touch systemd
    #[arg(long)]
    pub no_service: bool,
    #[arg(long, hide = true)]
    pub api_port: Option<u16>,
}

#[derive(Args, Debug, Clone)]
pub struct ConnectArgs {
    /// Pairing code from the Iran server
    pub pair: Option<String>,
    /// Update the config but do not restart the service
    #[arg(long)]
    pub no_restart: bool,
}

#[derive(Args, Debug, Clone)]
pub struct NewArgs {
    /// Comma-separated ports: each port becomes a tunnel named vpn-<port> with
    /// the same port on both servers
    #[arg(long)]
    pub ports: Option<String>,
    /// Tunnel name (default vpn-<remote>)
    #[arg(long)]
    pub name: Option<String>,
    /// Panel port on the foreign server
    #[arg(long)]
    pub local: Option<u16>,
    /// Public port on the Iran server (default: same as --local)
    #[arg(long)]
    pub remote: Option<u16>,
    /// Protocol: tcp, udp or both
    #[arg(long)]
    pub proto: Option<String>,
}

#[derive(Args, Debug, Clone)]
pub struct EditArgs {
    /// Tunnel name
    pub name: Option<String>,
    #[arg(long)]
    pub new_name: Option<String>,
    #[arg(long)]
    pub local: Option<u16>,
    #[arg(long)]
    pub remote: Option<u16>,
    #[arg(long)]
    pub proto: Option<String>,
}

#[derive(Args, Debug, Clone)]
pub struct DeleteArgs {
    /// Tunnel name
    pub name: Option<String>,
    /// Delete without a question
    #[arg(long)]
    pub yes: bool,
}

#[derive(Args, Debug, Clone)]
pub struct ListArgs {
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct StatusArgs {
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct LogsArgs {
    #[arg(short = 'n', long, default_value_t = 40)]
    pub lines: usize,
    #[arg(short, long)]
    pub follow: bool,
}

#[derive(Args, Debug, Clone)]
pub struct TuneArgs {
    /// Apply the tuning now
    #[arg(long)]
    pub now: bool,
    /// Apply the tuning now (same as --now)
    #[arg(long)]
    pub apply: bool,
    /// Show the last tuning report
    #[arg(long)]
    pub show: bool,
    #[arg(long)]
    pub enable: bool,
    #[arg(long)]
    pub disable: bool,
    #[arg(long)]
    pub interval: Option<u32>,
    /// on or off
    #[arg(long)]
    pub bbr: Option<String>,
    /// on or off
    #[arg(long)]
    pub mtu_auto: Option<String>,
    #[arg(long)]
    pub probe_target: Option<String>,
    /// Print nothing unless there is an error
    #[arg(long)]
    pub quiet: bool,
    /// Check which congestion control is available and what live sockets use
    #[arg(long)]
    pub verify: bool,
    /// Undo the last tuning run (restore congestion control, qdisc, MTU, files)
    #[arg(long)]
    pub rollback: bool,
}

#[derive(Args, Debug, Clone)]
pub struct SettingArgs {
    #[arg(long)]
    pub tunnel_port: Option<u16>,
    #[arg(long)]
    pub token: Option<String>,
    #[arg(long)]
    pub public_addr: Option<String>,
    #[arg(long)]
    pub server: Option<String>,
    #[arg(long)]
    pub api_port: Option<u16>,
    #[arg(long)]
    pub udp_packet_size: Option<u16>,
    /// Transport between the servers: tcp or ws (foreign server)
    #[arg(long)]
    pub transport: Option<String>,
    /// Number of parallel connections between the servers (1-8, foreign server)
    #[arg(long)]
    pub pool: Option<u32>,
}

#[derive(Args, Debug, Clone)]
pub struct UpdateArgs {
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Debug, Clone)]
pub struct UninstallArgs {
    #[arg(long)]
    pub yes: bool,
}

async fn run_daemon() -> i32 {
    let cfg = Config::load();
    if cfg.role.is_empty() {
        commands::die("Tunnel is not configured yet. Run: sudo tunnel setup");
    }
    let problems = cfg.validate();
    if !problems.is_empty() {
        commands::die(&format!("configuration problem: {}", problems.join("; ")));
    }
    logger::set_log_file(util::log_dir().join("tunnel.log"));
    let result: Result<(), Box<dyn std::error::Error + Send + Sync>> = if cfg.role == "iran" {
        entry::run_entry(cfg).await
    } else {
        relay::run_relay(cfg).await
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            logger::error(&format!("tunnel stopped: {}", e));
            1
        }
    }
}

async fn dispatch() -> i32 {
    let cli = Cli::parse();
    match cli.command {
        None => menu::menu(),
        Some(Commands::Run) => run_daemon().await,
        Some(Commands::Setup(args)) => commands::cmd_setup(&args),
        Some(Commands::Pair) => commands::cmd_pair(),
        Some(Commands::Connect(args)) => commands::cmd_connect(&args),
        Some(Commands::New(args)) => commands::cmd_new(&args),
        Some(Commands::Edit(args)) => commands::cmd_edit(&args),
        Some(Commands::Delete(args)) => commands::cmd_delete(&args),
        Some(Commands::List(args)) => commands::cmd_list(&args),
        Some(Commands::Status(args)) => commands::cmd_status(&args),
        Some(Commands::Start) => commands::cmd_start(),
        Some(Commands::Stop) => commands::cmd_stop(),
        Some(Commands::Restart) => commands::cmd_restart(),
        Some(Commands::Enable) => commands::cmd_enable(),
        Some(Commands::Disable) => commands::cmd_disable(),
        Some(Commands::Logs(args)) => commands::cmd_logs(&args),
        Some(Commands::Tune(args)) => commands::cmd_tune(&args),
        Some(Commands::Setting(args)) => commands::cmd_setting(&args),
        Some(Commands::Update(args)) => commands::cmd_update(&args),
        Some(Commands::Uninstall(args)) => commands::cmd_uninstall(&args),
    }
}

fn main() {
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("cannot start the async runtime: {}", e);
            std::process::exit(1);
        }
    };
    let code = runtime.block_on(dispatch());
    std::process::exit(code);
}
