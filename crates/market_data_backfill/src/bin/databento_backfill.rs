#[tokio::main]
async fn main() -> anyhow::Result<()> {
    monte_market_data::databento::run_backfill_from_env().await
}
