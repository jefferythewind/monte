use super::*;
use crate::RuntimeBuildOptions;
use algo_mm_config::StrategyConfig;
use algo_mm_core::{OrderType, Side, TimeInForce};
use algo_mm_execution::{
    BatchSendError, CancelOrderRequest, SubmitOrderRequest, TimedActionLifecycle,
};
use algo_mm_post_trade::{
    ActionType, BboRecord, DecisionContextRecord, InMemoryPostTradeSink, PostTradeRecord,
    RecordStrategyMode,
};
use algo_mm_signals::SignalRegistry;

#[derive(Default)]
struct PartialVenue {
    timings: Vec<TimedActionLifecycle>,
    unhealthy: bool,
    /// Take every batch whole instead of failing its sell side.
    accepts: bool,
}

impl ExecutionVenue for PartialVenue {
    fn submit(&mut self, _: SubmitOrderRequest) -> Result<(), ExecutionError> {
        unreachable!()
    }
    fn cancel(&mut self, _: CancelOrderRequest) -> Result<(), ExecutionError> {
        unreachable!()
    }
    fn poll(&mut self) -> Vec<OrderEvent> {
        Vec::new()
    }
    fn defers_action_records_until_timing(&self) -> bool {
        true
    }
    fn poll_action_lifecycle_timestamps(&mut self) -> Vec<TimedActionLifecycle> {
        std::mem::take(&mut self.timings)
    }
    fn check_health(&mut self) -> Result<(), ExecutionError> {
        if self.unhealthy {
            return Err(ExecutionError::new("venue failed"));
        }
        Ok(())
    }
    fn send_batch(&mut self, requests: &[OrderRequest]) -> Result<(), BatchSendError> {
        if self.accepts {
            return Ok(());
        }
        // The buy-side transaction is queued; the sell-side transaction fails.
        Err(BatchSendError {
            error: ExecutionError::new("sell queue full"),
            sent_internal_order_ids: requests
                .iter()
                .filter(|r| r.side() == Side::Buy)
                .map(|r| r.internal_order_id().clone())
                .collect(),
        })
    }
}

/// A Quoter on `KURU1.MONUSDC` priced from `REF.MONUSDC`.
fn engine() -> StrategyEngine {
    let config = StrategyConfig::from_json(
        r#"
        {
          "actors": [
            {
              "id": "Quoter:runner",
              "type": "Quoter",
              "valuation": "Midpoint:fair",
              "instrument": "KURU1.MONUSDC",
              "quantity": 1000,
              "iterations_widen": 50,
              "iterations_max": 100,
              "baseline_edge_bps": 2,
              "prop_skew_entry": 0.5,
              "prop_skew_exit": 0.25,
              "prop_maintain": 0.3
            }
          ],
          "signals": [
            {
              "id": "Midpoint:fair",
              "type": "Midpoint",
              "instrument": "REF.MONUSDC"
            }
          ],
          "feeds": [
            {
              "instrument": "KURU1.MONUSDC"
            },
            {
              "instrument": "REF.MONUSDC"
            }
          ],
          "pnl_monitor_params": {
            "drawdown_reduce": 500,
            "drawdown_shutdown": 1500,
            "pnl_mark_resume_delay_seconds": 0
          }
        }
        "#,
    )
    .unwrap();
    StrategyEngine::from_config(
        &config,
        &RuntimeBuildOptions::new(0.01).with_strategy_id("Strategy:runner"),
        &SignalRegistry::with_builtins(),
    )
    .unwrap()
}

/// The record a Quoter on `KURU1.MONUSDC` writes for `request`.
fn action_record(request: &OrderRequest) -> ActionRecord {
    ActionRecord::from_order_request(
        request,
        DecisionContextRecord {
            strategy_id: "Strategy:runner".into(),
            prod_strategy_id: 0,
            actor_type: "Quoter".into(),
            strategy_mode: RecordStrategyMode::Normal,
            position_instr: 0.0,
            fair_value_signal_id: "Midpoint:fair".into(),
            fair_value: 100.0,
            fair_value_is_valid: true,
            bbo: BboRecord {
                best_bid_price: None,
                best_bid_quantity: None,
                best_ask_price: None,
                best_ask_quantity: None,
            },
            top_level_signals: Vec::new(),
        },
    )
}

#[test]
fn partial_batch_failure_preserves_both_legs_until_timing_arrives() {
    let mut runner = StrategyRunner::new(
        engine(),
        PartialVenue::default(),
        InMemoryPostTradeSink::new(),
    );
    let mut requests = Vec::new();
    for (side, old, new) in [
        (Side::Buy, "buy-old", "buy-new"),
        (Side::Sell, "sell-old", "sell-new"),
    ] {
        requests.push(OrderRequest::Cancel(CancelOrderRequest {
            timestamp: 1,
            internal_order_id: old.into(),
            venue_order_id: Some(old.into()),
            actor_id: "Quoter:runner".into(),
            instrument: "KURU1.MONUSDC".into(),
            side,
        }));
        requests.push(OrderRequest::Submit(SubmitOrderRequest {
            timestamp: 1,
            internal_order_id: new.into(),
            actor_id: "Quoter:runner".into(),
            instrument: "KURU1.MONUSDC".into(),
            side,
            price: 100.0,
            quantity: 1.0,
            order_type: OrderType::Limit,
            time_in_force: TimeInForce::Gtc,
            post_only: true,
        }));
    }
    // Successful IDs are not a prefix of the input.
    requests.swap(1, 2);
    let records: Vec<_> = requests.iter().map(action_record).collect();
    let error = runner
        .send_requests_and_write_action_records(&requests, &records)
        .unwrap_err();
    assert!(
        matches!(error, StrategyRunnerError::Venue(error) if error.message() == "sell queue full")
    );
    assert_eq!(runner.pending_action_records.len(), 2);
    for id in ["buy-old", "buy-new"] {
        assert!(
            runner
                .pending_action_records
                .contains_key(&InternalOrderId::from(id))
        );
    }
    assert!(runner.post_trade_sink.records().is_empty());
    // Even a stray timing for an unsent request must not resurrect its record.
    for id in ["buy-old", "buy-new", "sell-new"] {
        runner.venue.timings.push(TimedActionLifecycle::new(
            id.into(),
            ActionLifecycleTimestamps {
                send_start_ts: Some(10),
                send_done_ts: Some(20),
                ..Default::default()
            },
        ));
    }
    // The venue failing after it timed the sends must not lose their records.
    runner.venue.unhealthy = true;
    assert!(runner.poll_venue().is_err());
    assert!(runner.pending_action_records.is_empty());
    let written = runner.post_trade_sink.records();
    assert_eq!(written.len(), 2);
    for (record, id) in written.iter().zip(["buy-old", "buy-new"]) {
        let PostTradeRecord::Action(record) = record else {
            panic!("expected action")
        };
        assert_eq!(record.internal_order_id.as_ref().unwrap().as_str(), id);
        assert_eq!(record.lifecycle_timestamps.send_done_ts, Some(20));
    }
}

/// A cancel can wait for its timing beside the submit of the same order, as
/// when the order goes out behind a batch in flight and the strategy cancels
/// it before then. Each keeps its own record, and the venue's timings, which
/// come in the order it sent them, go to the submit first.
#[test]
fn a_submit_and_its_cancel_both_wait_for_timing() {
    let mut runner = StrategyRunner::new(
        engine(),
        PartialVenue {
            accepts: true,
            ..PartialVenue::default()
        },
        InMemoryPostTradeSink::new(),
    );
    let submit = OrderRequest::Submit(SubmitOrderRequest {
        timestamp: 1,
        internal_order_id: "a".into(),
        actor_id: "Quoter:runner".into(),
        instrument: "KURU1.MONUSDC".into(),
        side: Side::Buy,
        price: 100.0,
        quantity: 1.0,
        order_type: OrderType::Limit,
        time_in_force: TimeInForce::Gtc,
        post_only: true,
    });
    let cancel = OrderRequest::Cancel(CancelOrderRequest {
        timestamp: 2,
        internal_order_id: "a".into(),
        venue_order_id: None,
        actor_id: "Quoter:runner".into(),
        instrument: "KURU1.MONUSDC".into(),
        side: Side::Buy,
    });
    for request in [&submit, &cancel] {
        runner
            .send_requests_and_write_action_records(
                std::slice::from_ref(request),
                &[action_record(request)],
            )
            .unwrap();
    }
    assert!(runner.post_trade_sink.records().is_empty());
    for start in [10, 30] {
        runner.venue.timings.push(TimedActionLifecycle::new(
            "a".into(),
            ActionLifecycleTimestamps {
                send_start_ts: Some(start),
                ..Default::default()
            },
        ));
    }
    runner.poll_venue().unwrap();
    assert!(runner.pending_action_records.is_empty());
    let written: Vec<_> = runner
        .post_trade_sink
        .records()
        .iter()
        .map(|record| {
            let PostTradeRecord::Action(record) = record else {
                panic!("expected action")
            };
            (
                record.action_type,
                record.lifecycle_timestamps.send_start_ts,
            )
        })
        .collect();
    assert_eq!(
        written,
        [
            (ActionType::Submit, Some(10)),
            (ActionType::Cancel, Some(30))
        ]
    );
}

/// Counts how often the runner reads the venue's action timings.
#[derive(Default)]
struct CountingVenue {
    timing_reads: usize,
}

impl ExecutionVenue for CountingVenue {
    fn submit(&mut self, _: SubmitOrderRequest) -> Result<(), ExecutionError> {
        unreachable!()
    }
    fn cancel(&mut self, _: CancelOrderRequest) -> Result<(), ExecutionError> {
        unreachable!()
    }
    fn poll(&mut self) -> Vec<OrderEvent> {
        Vec::new()
    }
    fn defers_action_records_until_timing(&self) -> bool {
        true
    }
    fn poll_action_lifecycle_timestamps(&mut self) -> Vec<TimedActionLifecycle> {
        self.timing_reads += 1;
        Vec::new()
    }
}

/// The live loop polls the venue at least twice per market-data message, and
/// nearly every poll finds nothing; such a poll reads the timings once.
#[test]
fn a_poll_with_no_events_reads_timings_once() {
    let mut runner = StrategyRunner::new(
        engine(),
        CountingVenue::default(),
        InMemoryPostTradeSink::new(),
    );

    assert!(runner.poll_venue().unwrap().is_empty());
    assert_eq!(runner.venue.timing_reads, 1);

    let (fair_values, books) = (BTreeMap::new(), BTreeMap::new());
    assert!(
        runner
            .poll_venue_with_context(&fair_values, &books)
            .unwrap()
            .is_empty()
    );
    assert_eq!(runner.venue.timing_reads, 2);
}

/// A venue that reports accepts' venue times after the accepts.
#[derive(Default)]
struct VenueTimesVenue {
    times: Vec<algo_mm_execution::VenueTime>,
}

impl ExecutionVenue for VenueTimesVenue {
    fn submit(&mut self, _: SubmitOrderRequest) -> Result<(), ExecutionError> {
        unreachable!()
    }
    fn cancel(&mut self, _: CancelOrderRequest) -> Result<(), ExecutionError> {
        unreachable!()
    }
    fn poll(&mut self) -> Vec<OrderEvent> {
        Vec::new()
    }
    fn poll_venue_times(&mut self) -> Vec<algo_mm_execution::VenueTime> {
        std::mem::take(&mut self.times)
    }
}

/// Keeps each response written, with its timing.
#[derive(Default)]
struct ResponseSink {
    responses: Vec<(OrderEvent, ResponseLifecycleTimestamps)>,
}

impl PostTradeSink for ResponseSink {
    type Error = std::convert::Infallible;

    fn write_record(&mut self, _: PostTradeRecord) -> Result<(), Self::Error> {
        Ok(())
    }

    fn write_order_response_with_timing(
        &mut self,
        event: &OrderEvent,
        _: Option<&algo_mm_post_trade::FillRecord>,
        _: u64,
        _: Option<BboRecord>,
        timing: ResponseLifecycleTimestamps,
    ) -> Result<(), Self::Error> {
        self.responses.push((event.clone(), timing));
        Ok(())
    }
}

fn response_cycle(event: OrderEvent) -> StrategyEngineOrderEventCycle {
    StrategyEngineOrderEventCycle {
        response_order_event: Some(event.clone()),
        applied_order_event: Some(event),
        metrics: None,
        response_bbo: None,
        order_intents: Vec::new(),
        order_requests: Vec::new(),
        action_records: Vec::new(),
        fill_record: None,
    }
}

fn accepted(id: &str) -> OrderEvent {
    OrderEvent::Accepted {
        timestamp: 1,
        internal_order_id: id.into(),
        venue_order_id: "77".into(),
        transaction_hash: None,
    }
}

/// An accept whose venue time follows is applied at once, but its record
/// waits for the venue time, and is written with it.
#[test]
fn an_accept_record_waits_for_its_venue_time() {
    let mut runner = StrategyRunner::new(
        engine(),
        VenueTimesVenue::default(),
        ResponseSink::default(),
    );
    runner
        .handle_order_event_cycle_outputs_with_timing(
            &response_cycle(accepted("a")),
            ResponseLifecycleTimestamps::default(),
            true,
        )
        .unwrap();
    assert!(runner.post_trade_sink.responses.is_empty());
    runner.venue.times.push(algo_mm_execution::VenueTime {
        internal_order_id: "a".into(),
        venue_ts: Some(5),
    });
    runner.poll_venue().unwrap();
    assert!(runner.pending_venue_time_responses.is_empty());
    assert!(matches!(
        runner.post_trade_sink.responses.as_slice(),
        [(OrderEvent::Accepted { .. }, timing)] if timing.venue_ts == Some(5)
    ));
}

/// An order's records stay in order: an accept still waiting for its venue
/// time is written, without one, before a later response of its order.
#[test]
fn a_waiting_accept_record_goes_before_its_orders_next_response() {
    let mut runner = StrategyRunner::new(
        engine(),
        VenueTimesVenue::default(),
        ResponseSink::default(),
    );
    runner
        .handle_order_event_cycle_outputs_with_timing(
            &response_cycle(accepted("a")),
            ResponseLifecycleTimestamps::default(),
            true,
        )
        .unwrap();
    let cancelled = OrderEvent::CancelAccepted {
        timestamp: 2,
        internal_order_id: "a".into(),
        transaction_hash: None,
    };
    runner
        .handle_order_event_cycle_outputs_with_timing(
            &response_cycle(cancelled),
            ResponseLifecycleTimestamps {
                venue_ts: Some(2),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    assert!(matches!(
        runner.post_trade_sink.responses.as_slice(),
        [(OrderEvent::Accepted { .. }, accept_timing), (OrderEvent::CancelAccepted { .. }, _)]
            if accept_timing.venue_ts.is_none()
    ));
    assert!(runner.pending_venue_time_responses.is_empty());
}
