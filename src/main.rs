#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

use anyhow::Result;
use clap::Parser;
use clash_nodepilot::cli::{run_cli_test, run_cli_validate, Cli, Commands};
use clash_nodepilot::{gui, platform};

fn main() -> Result<()> {
    platform::install_panic_hook();
    platform::attach_parent_console_if_cli();
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    match cli.command {
        Some(Commands::Test(args)) => rt.block_on(run_cli_test(cli.core.as_deref(), *args)),
        Some(Commands::Validate { file }) => {
            rt.block_on(run_cli_validate(cli.core.as_deref(), file))
        }
        None => gui::run_gui(rt, cli.core),
    }
}
