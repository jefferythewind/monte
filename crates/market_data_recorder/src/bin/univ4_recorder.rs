#[tokio::main]
async fn main() -> anyhow::Result<()> {
    eprintln!("{}", algo_mm_core::startup_line!());
    algo_mm_market_data::univ4::run_from_env().await
}
