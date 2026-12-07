#[tokio::main]
async fn main() -> anyhow::Result<()> {
    eprintln!("{}", monte_core::startup_line!());
    monte_market_data::univ4::run_from_env().await
}
