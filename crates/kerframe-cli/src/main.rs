//! `kerframe` command-line composition root: global allocator, tracing setup, CLI subcommands
//! (`render`, `probe`, `encoders`), export orchestration and (later) GUI/MCP wiring.
use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    tracing::info!("kerframe skeleton");
    Ok(())
}
