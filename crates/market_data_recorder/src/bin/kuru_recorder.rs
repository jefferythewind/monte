use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    eprintln!("{}", monte_core::startup_line!());
    monte_market_data::kuru::run_from_env().await
}
