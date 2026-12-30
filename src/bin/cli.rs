// Dedicated console-subsystem CLI binary (`clash-nodepilot-cli`).
// Unlike `clash-nodepilot`, this binary never hides the Windows console, so CI/CD
// pipelines, PowerShell scripts, and cron jobs receive clean stdout/stderr & exit codes.
use anyhow::Result;
use clap::{CommandFactory, Parser};
use clash_nodepilot::cli::{run_cli_test, run_cli_validate, Cli, Commands};
use clash_nodepilot::platform;

fn main() -> Result<()> {
    platform::install_panic_hook();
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
        None => {
            let mut cmd = Cli::command();
            cmd.print_help()?;
            println!();
            Ok(())
        }
    }
}
