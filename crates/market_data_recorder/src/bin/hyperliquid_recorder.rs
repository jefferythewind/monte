// One thread: it polls epoll itself, so a message wakes it directly. On
// the multi-thread runtime a worker polled epoll and then woke this thread,
// two wakeups a message: about 40 us more at the median in the recorder
// latency benchmarks.
#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    eprintln!("{}", algo_mm_core::startup_line!());
    algo_mm_market_data::hyperliquid::run_from_env().await
}
