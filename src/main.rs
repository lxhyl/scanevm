mod cache;
mod chains;
mod client;
mod commands;
mod config;
mod diamond;
mod error;
mod fetch;
mod output;
mod proxy;
mod rpc;
mod sources;
mod trace;
mod tx;
mod util;

use clap::{Parser, Subcommand};
use colored::Colorize;
use config::Config;
use error::Result;

use commands::{chains::ChainsArgs, config::ConfigArgs, contract::ContractCommand, tx::TxArgs};

#[derive(Debug, Parser)]
#[command(
    name = "scanevm",
    about = "scanevm — fetch verified contract source, ABI and bytecode across EVM chains",
    version,
    after_help = EXIT_CODES_HELP
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,

    /// Bypass the local response cache for this run (skip both read and write).
    /// Note: upgradeable (proxy) contracts are never cached regardless.
    #[arg(long, global = true)]
    no_cache: bool,
}

/// Shown at the bottom of `--help`. Most commands accept `--json` for
/// machine-readable output; env vars: ETHERSCAN_API_KEYS, SCANEVM_NO_CACHE.
const EXIT_CODES_HELP: &str = "\
Exit codes:
  0  success
  2  usage / config error (unknown chain, bad input)
  3  network error
  4  rate limited (retryable)
  5  invalid API key
  6  API error
  7  not found (no contract code at the address, or no such transaction)
  8  contract source not verified

Source comes from Sourcify, Etherscan, Blockscout and Routescan, in each chain's
order (see `scanevm chains`). No key is needed: an Etherscan key (config set-key K1
K2 ...) adds Etherscan as a source and as a fallback for chain reads. Verified
non-proxy source is cached permanently; proxy (upgradeable) contracts are always
fetched fresh. Pass --no-cache to skip the cache entirely for one run.
Env: ETHERSCAN_API_KEYS (comma-separated pool), ETHERSCAN_API_KEY, SCANEVM_NO_CACHE=1.";

#[derive(Debug, Subcommand)]
enum Commands {
    #[command(flatten)]
    Contract(ContractCommand),
    /// List the contracts a transaction ran, in call order, and download their source
    ///
    /// The call trace comes from your --rpc if given, else the chain's Blockscout
    /// raw trace, else a public RPC known to trace. With none of those, the
    /// receipt's contracts are listed (the one called and every event emitter)
    /// and the list is marked incomplete. Each contract's source is fetched as
    /// `source` does.
    Tx(TxArgs),
    /// List supported chains
    Chains(ChainsArgs),
    /// Configure the optional Etherscan API key(s) and defaults
    Config(ConfigArgs),
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let cli = Cli::parse();
    let mut cfg = Config::load();
    cfg.no_cache = cli.no_cache;
    if let Err(e) = run(cli.command, &cfg).await {
        eprintln!("{} {}", "error:".red().bold(), e);
        std::process::exit(e.exit_code());
    }
}

async fn run(command: Commands, cfg: &Config) -> Result<()> {
    match command {
        Commands::Contract(cmd) => commands::contract::run(&cmd, cfg).await,
        Commands::Tx(args) => commands::tx::run(&args, cfg).await,
        Commands::Chains(args) => commands::chains::run(&args, cfg).await,
        Commands::Config(args) => commands::config::run(&args, cfg).await,
    }
}
