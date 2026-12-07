use monte_signals::SignalRegistry;
use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    monte_runtime::bot::run_cli(env::args().skip(1), &SignalRegistry::with_builtins())
}
