use crate::OrderStatus;
use algo_mm_core::ClientOrderId;
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum OrderManagerError {
    InvalidOrder {
        field: &'static str,
        message: String,
    },
    UnknownOrder(ClientOrderId),
    InvalidTransition {
        client_order_id: ClientOrderId,
        status: OrderStatus,
        event: &'static str,
    },
}

impl fmt::Display for OrderManagerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOrder { field, message } => {
                write!(f, "invalid order field {field}: {message}")
            }
            Self::UnknownOrder(client_order_id) => {
                write!(f, "unknown order {client_order_id}")
            }
            Self::InvalidTransition {
                client_order_id,
                status,
                event,
            } => {
                write!(
                    f,
                    "cannot apply {event} to order {client_order_id} in status {status:?}"
                )
            }
        }
    }
}

impl std::error::Error for OrderManagerError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionError {
    message: String,
}

impl ExecutionError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}

impl std::error::Error for ExecutionError {}

/// A failed batch dispatch together with every request already handed to the venue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchSendError<E> {
    error: E,
    dispatched_client_order_ids: Vec<ClientOrderId>,
}

impl<E> BatchSendError<E> {
    pub fn new(error: E, dispatched_client_order_ids: Vec<ClientOrderId>) -> Self {
        Self {
            error,
            dispatched_client_order_ids,
        }
    }

    pub fn none_dispatched(error: E) -> Self {
        Self::new(error, Vec::new())
    }

    pub fn error(&self) -> &E {
        &self.error
    }

    pub fn dispatched_client_order_ids(&self) -> &[ClientOrderId] {
        &self.dispatched_client_order_ids
    }

    pub fn into_parts(self) -> (E, Vec<ClientOrderId>) {
        (self.error, self.dispatched_client_order_ids)
    }

    pub fn map_error<T>(self, map: impl FnOnce(E) -> T) -> BatchSendError<T> {
        let (error, dispatched_client_order_ids) = self.into_parts();
        BatchSendError::new(map(error), dispatched_client_order_ids)
    }
}

impl<E: fmt::Display> fmt::Display for BatchSendError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl<E: std::error::Error + 'static> std::error::Error for BatchSendError<E> {}
