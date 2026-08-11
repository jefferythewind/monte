mod error;
mod event;
mod manager;
mod order;
mod request;
mod transitions;
mod venue;

pub use error::{BatchSendError, ExecutionError, OrderManagerError};
pub use event::{FillLiquidity, OrderEvent};
pub use manager::OrderManager;
pub use order::{CancelOrderIdentifier, LiveOrder, OrderStatus};
pub use request::{
    CancelOrderRequest, GenericCancel, GenericModify, GenericOrder, ModifyOrderRequest,
    OrderRequest, SubmitOrderRequest,
};
pub use venue::{
    ExecutionVenue, Gateway, RecordingExecutionVenue, TimedActionLifecycle, TimedOrderEvent,
};

#[cfg(test)]
mod tests;
