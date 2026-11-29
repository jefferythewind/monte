from __future__ import annotations

from algo_trading.signal_sampling import BookSampler, SignalSamplingSpec, TimeLookahead
from algo_trading.signal_sampling.historical_research import HistoricalResearchClient, HistoricalResearchConfig
from algo_trading.signals import Midpoint


client = HistoricalResearchClient(
    # Which colo's recordings to replay; its trees are /data/market_data/fal
    # and /data/algo-mm-catalog/fal unless given.
    HistoricalResearchConfig(
        colo="fal",
        remote="hetzner:team-market-data",
    )
)

instrument = "COINBASE.MONUSD"
mid = Midpoint(instrument)

spec = SignalSamplingSpec(
    signals=[mid],
    output_signals=[mid],
    lookaheads=[TimeLookahead(mid, seconds=1.0)],
    samplers=[BookSampler(instrument, bbo_price_only=True)],
    start_ts="2026-06-20T00:00:00Z",
    end_ts="2026-06-20T00:05:00Z",
)

client.sample_signals(
    spec,
    output_path="coinbase_monusd_midpoint.csv",
)
