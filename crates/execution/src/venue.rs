use crate::{
    BatchSendError, CancelOrderRequest, ExecutionError, GenericCancel, GenericModify, GenericOrder,
    ModifyOrderRequest, OrderEvent, OrderRequest, SubmitOrderRequest,
};
use algo_mm_core::{
    ActionLifecycleTimestamps, ClientOrderId, ResponseLifecycleTimestamps, Timestamp,
};
use std::collections::VecDeque;

#[derive(Clone, Debug, PartialEq)]
pub struct TimedOrderEvent {
    pub event: OrderEvent,
    pub timing: ResponseLifecycleTimestamps,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TimedActionLifecycle {
    pub client_order_id: ClientOrderId,
    pub timing: ActionLifecycleTimestamps,
}

impl TimedActionLifecycle {
    pub fn new(client_order_id: ClientOrderId, timing: ActionLifecycleTimestamps) -> Self {
        Self {
            client_order_id,
            timing,
        }
    }
}

impl TimedOrderEvent {
    pub fn new(event: OrderEvent, timing: ResponseLifecycleTimestamps) -> Self {
        Self { event, timing }
    }

    pub fn untimed(event: OrderEvent) -> Self {
        Self {
            event,
            timing: ResponseLifecycleTimestamps::default(),
        }
    }
}

pub trait ExecutionVenue {
    fn submit(&mut self, request: SubmitOrderRequest) -> Result<(), ExecutionError>;
    fn modify(&mut self, request: ModifyOrderRequest) -> Result<(), ExecutionError>;
    fn cancel(&mut self, request: CancelOrderRequest) -> Result<(), ExecutionError>;
    fn poll(&mut self) -> Vec<OrderEvent>;
    fn poll_with_timing(&mut self) -> Vec<TimedOrderEvent> {
        self.poll()
            .into_iter()
            .map(TimedOrderEvent::untimed)
            .collect()
    }
    fn defers_action_records_until_timing(&self) -> bool {
        false
    }
    fn poll_action_lifecycle_timestamps(&mut self) -> Vec<TimedActionLifecycle> {
        Vec::new()
    }
    fn check_health(&mut self) -> Result<(), ExecutionError> {
        Ok(())
    }

    /// Dispatches all requests produced by one strategy cycle.
    ///
    /// This interface does not promise atomicity. Adapters may override it to let their client use
    /// a supported batch transport; the default preserves the existing sequential behavior. On
    /// failure, adapters must identify every request that was already dispatched.
    fn send_batch(
        &mut self,
        requests: &[OrderRequest],
    ) -> Result<(), BatchSendError<ExecutionError>> {
        let mut dispatched_client_order_ids = Vec::with_capacity(requests.len());
        for request in requests {
            if let Err(error) = self.send(request.clone()) {
                return Err(BatchSendError::new(error, dispatched_client_order_ids));
            }
            dispatched_client_order_ids.push(request.client_order_id().clone());
        }
        Ok(())
    }

    fn send(&mut self, request: OrderRequest) -> Result<(), ExecutionError> {
        match request {
            OrderRequest::Submit(request) => self.submit(request),
            OrderRequest::Modify(request) => self.modify(request),
            OrderRequest::Cancel(request) => self.cancel(request),
        }
    }
}

pub trait Gateway {
    type ExchangeOrder;
    type ExchangeModify;
    type ExchangeCancel;

    fn submit_order(
        &mut self,
        timestamp: Timestamp,
        order: GenericOrder,
    ) -> Result<Self::ExchangeOrder, ExecutionError>;
    fn modify_order(
        &mut self,
        timestamp: Timestamp,
        modify: GenericModify,
    ) -> Result<Self::ExchangeModify, ExecutionError>;
    fn cancel_order(
        &mut self,
        timestamp: Timestamp,
        cancel: GenericCancel,
    ) -> Result<Self::ExchangeCancel, ExecutionError>;
    fn poll_order_events(&mut self) -> Vec<OrderEvent>;
}

#[derive(Default)]
pub struct RecordingExecutionVenue {
    batches: Vec<Vec<OrderRequest>>,
    events: VecDeque<OrderEvent>,
}

impl RecordingExecutionVenue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn requests(&self) -> Vec<OrderRequest> {
        self.batches.iter().flatten().cloned().collect()
    }

    pub fn batches(&self) -> &[Vec<OrderRequest>] {
        &self.batches
    }

    pub fn push_event(&mut self, event: OrderEvent) {
        self.events.push_back(event);
    }
}

impl ExecutionVenue for RecordingExecutionVenue {
    fn submit(&mut self, request: SubmitOrderRequest) -> Result<(), ExecutionError> {
        self.batches.push(vec![OrderRequest::Submit(request)]);
        Ok(())
    }

    fn cancel(&mut self, request: CancelOrderRequest) -> Result<(), ExecutionError> {
        self.batches.push(vec![OrderRequest::Cancel(request)]);
        Ok(())
    }

    fn modify(&mut self, request: ModifyOrderRequest) -> Result<(), ExecutionError> {
        self.batches.push(vec![OrderRequest::Modify(request)]);
        Ok(())
    }

    fn send_batch(
        &mut self,
        requests: &[OrderRequest],
    ) -> Result<(), BatchSendError<ExecutionError>> {
        self.batches.push(requests.to_vec());
        Ok(())
    }

    fn poll(&mut self) -> Vec<OrderEvent> {
        self.events.drain(..).collect()
    }
}
