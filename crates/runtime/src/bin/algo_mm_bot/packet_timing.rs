//! How long the live loop takes to turn around each packet, from the moment
//! its envelope comes off the NATS socket to the moment the strategy's cycles
//! have run and any orders they sent are queued at the venue.
//!
//! Every packet is timed, not only those that send orders, so the cost of the
//! packets that change nothing shows too. Times use the monotonic clock and go
//! into fixed-size log-linear histograms, so recording allocates nothing. The
//! live loop prints them, and clears them, with each status line: each
//! `packet-timing` line covers the packets since the one before.

use std::fmt::Write as _;
use std::time::Instant;

/// Sub-buckets per power of two: 16 keeps every reported quantile within
/// 1/16 (6.25%) of the true value.
const SUB_BUCKET_BITS: u32 = 4;
const SUB_BUCKETS: usize = 1 << SUB_BUCKET_BITS;
/// Values below `SUB_BUCKETS` ns get a bucket each; every power of two above
/// gets `SUB_BUCKETS`.
const BUCKETS: usize = (64 - SUB_BUCKET_BITS as usize + 1) * SUB_BUCKETS;

/// A log-linear histogram of nanosecond durations.
#[derive(Clone)]
pub(super) struct LatencyHistogram {
    counts: [u64; BUCKETS],
    count: u64,
    sum_ns: u128,
    max_ns: u64,
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self {
            counts: [0; BUCKETS],
            count: 0,
            sum_ns: 0,
            max_ns: 0,
        }
    }
}

impl LatencyHistogram {
    pub(super) fn record(&mut self, ns: u64) {
        self.counts[bucket_index(ns)] += 1;
        self.count += 1;
        self.sum_ns += u128::from(ns);
        self.max_ns = self.max_ns.max(ns);
    }

    pub(super) fn count(&self) -> u64 {
        self.count
    }

    /// The smallest bucket upper bound at or above the `quantile` share of
    /// values, capped at the exact maximum: never below the true quantile,
    /// and at most 1/16 above it.
    pub(super) fn quantile_ns(&self, quantile: f64) -> Option<u64> {
        if self.count == 0 {
            return None;
        }
        let rank = ((quantile * self.count as f64).ceil() as u64).clamp(1, self.count);
        let mut seen = 0;
        for (index, count) in self.counts.iter().enumerate() {
            seen += count;
            if seen >= rank {
                return Some(bucket_upper_ns(index).min(self.max_ns));
            }
        }
        Some(self.max_ns)
    }

    pub(super) fn mean_ns(&self) -> Option<u64> {
        (self.count > 0).then(|| (self.sum_ns / u128::from(self.count)) as u64)
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// `p50:3.4,p90:15.0,p99:30.1,p99.9:52.0,max:4638.7,mean:6.3` in µs, or
    /// `none` when nothing was recorded.
    fn summary_us(&self) -> String {
        if self.count == 0 {
            return "none".to_owned();
        }
        let us = |ns: u64| ns as f64 / 1_000.0;
        let mut out = String::new();
        for (label, quantile) in [("p50", 0.5), ("p90", 0.9), ("p99", 0.99), ("p99.9", 0.999)] {
            let value = self.quantile_ns(quantile).unwrap_or_default();
            let _ = write!(out, "{label}:{:.1},", us(value));
        }
        let _ = write!(
            out,
            "max:{:.1},mean:{:.1}",
            us(self.max_ns),
            us(self.mean_ns().unwrap_or_default())
        );
        out
    }
}

fn bucket_index(ns: u64) -> usize {
    if ns < SUB_BUCKETS as u64 {
        return ns as usize;
    }
    let msb = 63 - ns.leading_zeros();
    let shift = msb - SUB_BUCKET_BITS;
    let sub = (ns >> shift) as usize & (SUB_BUCKETS - 1);
    (shift as usize + 1) * SUB_BUCKETS + sub
}

fn bucket_upper_ns(index: usize) -> u64 {
    if index < SUB_BUCKETS {
        return index as u64;
    }
    let shift = (index / SUB_BUCKETS - 1) as u32;
    let sub = (index % SUB_BUCKETS) as u64;
    let lower = (SUB_BUCKETS as u64 + sub) << shift;
    lower.saturating_add((1u64 << shift) - 1)
}

/// The live loop's per-packet turnaround, split where it can be measured:
///
/// - `parse`: socket read to parsed envelope.
/// - `process`: parsed envelope to the strategy's cycles done: the loop's
///   per-envelope bookkeeping, feed checks, Feeds, Signals, Actors, action
///   records, and handing orders to the venue.
/// - `total`: socket read to cycles done, for every packet.
/// - `total_with_orders`: `total` for the packets whose cycles sent orders.
#[derive(Clone, Default)]
pub(super) struct PacketTimings {
    pub(super) parse: LatencyHistogram,
    pub(super) process: LatencyHistogram,
    pub(super) total: LatencyHistogram,
    pub(super) total_with_orders: LatencyHistogram,
}

impl PacketTimings {
    /// Record one packet from the three instants the loop took around it.
    pub(super) fn record(
        &mut self,
        received: Instant,
        parsed: Instant,
        processed: Instant,
        sent_orders: bool,
    ) {
        let parse = duration_ns(received, parsed);
        let process = duration_ns(parsed, processed);
        let total = duration_ns(received, processed);
        self.parse.record(parse);
        self.process.record(process);
        self.total.record(total);
        if sent_orders {
            self.total_with_orders.record(total);
        }
    }

    /// The `packet-timing` line for the packets since the last one, which it
    /// clears.
    pub(super) fn take_line(&mut self, mode: &str) -> String {
        let line = format!(
            "{mode} packet-timing packets={} packets_with_orders={} parse_us={} process_us={} total_us={} total_with_orders_us={}",
            self.total.count(),
            self.total_with_orders.count(),
            self.parse.summary_us(),
            self.process.summary_us(),
            self.total.summary_us(),
            self.total_with_orders.summary_us(),
        );
        self.parse.clear();
        self.process.clear();
        self.total.clear();
        self.total_with_orders.clear();
        line
    }
}

fn duration_ns(from: Instant, to: Instant) -> u64 {
    u64::try_from(to.saturating_duration_since(from).as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn small_values_get_exact_buckets() {
        for ns in 0..SUB_BUCKETS as u64 {
            assert_eq!(bucket_index(ns), ns as usize);
            assert_eq!(bucket_upper_ns(bucket_index(ns)), ns);
        }
    }

    #[test]
    fn every_value_falls_inside_its_bucket_within_a_sixteenth() {
        let mut values = vec![16, 17, 31, 32, 33, 63, 64, 1_000, 1_023, 1_024, 149_812];
        values.extend([3_600_000_000_000, u64::MAX / 3, u64::MAX - 1, u64::MAX]);
        for ns in values {
            let index = bucket_index(ns);
            assert!(index < BUCKETS, "{ns} -> {index}");
            let upper = bucket_upper_ns(index);
            assert!(upper >= ns, "{ns}: upper {upper}");
            assert!(
                (upper - ns) as f64 <= ns as f64 / SUB_BUCKETS as f64,
                "{ns}: upper {upper}"
            );
            if index > 0 {
                assert!(bucket_upper_ns(index - 1) < ns, "{ns}: previous bucket");
            }
        }
    }

    #[test]
    fn bucket_bounds_are_contiguous() {
        for index in 1..BUCKETS {
            assert_eq!(
                bucket_index(bucket_upper_ns(index - 1) + 1),
                index,
                "bucket {index}"
            );
            assert_eq!(
                bucket_index(bucket_upper_ns(index)),
                index,
                "bucket {index}"
            );
        }
    }

    #[test]
    fn quantiles_never_undershoot_and_stay_within_a_sixteenth() {
        let mut histogram = LatencyHistogram::default();
        for us in 1..=1_000u64 {
            histogram.record(us * 1_000);
        }
        for (quantile, exact) in [(0.5, 500_000u64), (0.9, 900_000), (0.99, 990_000)] {
            let reported = histogram.quantile_ns(quantile).unwrap();
            assert!(reported >= exact, "{quantile}: {reported}");
            assert!(
                reported as f64 <= exact as f64 * 1.0625,
                "{quantile}: {reported}"
            );
        }
        assert_eq!(histogram.quantile_ns(1.0), Some(1_000_000));
        assert_eq!(histogram.mean_ns(), Some(500_500));
    }

    #[test]
    fn quantiles_are_capped_at_the_maximum() {
        let mut histogram = LatencyHistogram::default();
        histogram.record(1_000_001);
        assert_eq!(histogram.quantile_ns(0.5), Some(1_000_001));
    }

    #[test]
    fn an_empty_histogram_reports_none() {
        let histogram = LatencyHistogram::default();
        assert_eq!(histogram.quantile_ns(0.5), None);
        assert_eq!(histogram.mean_ns(), None);
        assert_eq!(histogram.summary_us(), "none");
    }

    #[test]
    fn packet_timings_split_the_turnaround_and_clear_on_each_line() {
        let mut timings = PacketTimings::default();
        let received = Instant::now();
        let parsed = received + Duration::from_micros(3);
        timings.record(received, parsed, parsed + Duration::from_micros(7), false);
        timings.record(received, parsed, parsed + Duration::from_micros(97), true);

        assert_eq!(timings.total.count(), 2);
        assert_eq!(timings.total_with_orders.count(), 1);
        assert_eq!(timings.parse.quantile_ns(1.0), Some(3_000));
        assert_eq!(timings.process.quantile_ns(1.0), Some(97_000));
        assert_eq!(timings.total_with_orders.quantile_ns(0.5), Some(100_000));

        let line = timings.take_line("live");
        assert!(
            line.starts_with(
                "live packet-timing packets=2 packets_with_orders=1 parse_us=p50:3.0,"
            ),
            "{line}"
        );
        assert!(line.contains(" total_with_orders_us=p50:100.0,"), "{line}");
        assert!(line.contains(",max:100.0,mean:100.0"), "{line}");

        let empty = timings.take_line("live");
        assert_eq!(
            empty,
            "live packet-timing packets=0 packets_with_orders=0 parse_us=none process_us=none total_us=none total_with_orders_us=none"
        );
    }
}
