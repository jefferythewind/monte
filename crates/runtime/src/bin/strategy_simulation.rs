use anyhow::Result;
use monte_signals::SignalRegistry;
use std::env;

// Replay allocates and frees many small objects, which jemalloc handles much
// faster than glibc's allocator. Set here, not in a library, so the live bot
// keeps the system allocator.
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

fn main() -> Result<()> {
    monte_runtime::strategy_simulation::run_cli(
        env::args().skip(1),
        &SignalRegistry::with_builtins(),
    )
}
