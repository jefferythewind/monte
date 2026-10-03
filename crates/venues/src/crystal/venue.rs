mod reconcile;
use super::{
    CrystalCall, CrystalEvent, CrystalMarketParams, CrystalReceipt, CrystalTransport,
    CrystalVaultCall, Result, error,
};
use algo_mm_core::{ClientOrderId, OrderType, Side, TimeInForce, VenueOrderId};
use algo_mm_execution::{
    BatchSendError, CancelOrderRequest, ExecutionError, ExecutionVenue, FillLiquidity,
    ModifyOrderRequest, OrderEvent, OrderRequest, SubmitOrderRequest,
};
use reconcile::apply;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone)]
pub(super) struct Order {
    cloid: u16,
    side: Side,
    raw_price: u128,
    raw_size: u128,
    remaining: f64,
    live: bool,
    ioc: bool,
}
#[derive(Clone)]
pub(super) enum Action {
    Submit,
    Cancel,
    Modify {
        price: u128,
        size: u128,
        quantity: f64,
    },
}
#[derive(Clone, Default)]
pub(super) struct State {
    orders: BTreeMap<ClientOrderId, Order>,
    pending: HashMap<String, Vec<(ClientOrderId, Action)>>,
    next_cloid: u16,
}

/// Synchronous submission; confirmation and maker fills arrive through poll.
/// Use a dedicated account with no pre-existing orders. Client IDs are never
/// reused during a session. Crystal cloIds are reused only after confirmation
/// of a terminal state and resolution of all pending actions for that order.
pub struct CrystalExecutionVenue<T> {
    transport: T,
    params: CrystalMarketParams,
    router: String,
    owner: String,
    deposited_balances: bool,
    vault: bool,
    state: State,
    health: Option<ExecutionError>,
}

pub struct CrystalVaultExecutionVenue<T>(CrystalExecutionVenue<T>);

#[derive(Clone, Debug, PartialEq)]
pub struct CrystalVaultBalances {
    pub vault_address: String,
    pub quote_balance: f64,
    pub base_balance: f64,
    pub available_quote_balance: f64,
    pub available_base_balance: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CrystalExecutionLimits {
    pub max_base_quantity: Option<f64>,
    pub max_quote_notional: Option<f64>,
}

pub struct GuardedCrystalExecutionVenue<V> {
    inner: V,
    limits: CrystalExecutionLimits,
}

impl<V> GuardedCrystalExecutionVenue<V> {
    pub fn new(inner: V, limits: CrystalExecutionLimits) -> Self {
        Self { inner, limits }
    }

    pub fn inner(&self) -> &V {
        &self.inner
    }

    fn check_order(
        &self,
        action: &str,
        id: &ClientOrderId,
        price: f64,
        quantity: f64,
    ) -> Result<()> {
        if let Some(max) = self.limits.max_base_quantity {
            if !max.is_finite() || max <= 0.0 {
                return Err(error(
                    "Crystal max_order_quantity must be positive and finite",
                ));
            }
            if quantity > max {
                return Err(error(format!(
                    "Crystal {action} for {id} exceeds max_order_quantity: {quantity} > {max}"
                )));
            }
        }
        if let Some(max) = self.limits.max_quote_notional {
            if !max.is_finite() || max <= 0.0 {
                return Err(error(
                    "Crystal max_order_quote_notional must be positive and finite",
                ));
            }
            if price * quantity > max {
                return Err(error(format!(
                    "Crystal {action} for {id} exceeds max_order_quote_notional: {} > {max}",
                    price * quantity
                )));
            }
        }
        Ok(())
    }
}

impl<T: CrystalTransport> CrystalExecutionVenue<T> {
    pub fn new(
        transport: T,
        params: CrystalMarketParams,
        router: String,
        owner: String,
        deposited_balances: bool,
    ) -> Result<Self> {
        params.validate()?;
        super::abi::address(&router)?;
        super::abi::address(&owner)?;
        Ok(Self {
            transport,
            params,
            router,
            owner,
            deposited_balances,
            vault: false,
            state: State {
                next_cloid: 1,
                ..State::default()
            },
            health: None,
        })
    }

    fn new_vault(
        transport: T,
        params: CrystalMarketParams,
        router: String,
        owner: String,
    ) -> Result<Self> {
        let mut venue = Self::new(transport, params, router, owner, false)?;
        venue.vault = true;
        Ok(venue)
    }
    pub fn transport(&self) -> &T {
        &self.transport
    }
    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }
    pub fn market(&self) -> &CrystalMarketParams {
        &self.params
    }
    pub fn owner(&self) -> &str {
        &self.owner
    }

    fn existing(
        &self,
        id: &ClientOrderId,
        venue_id: &Option<VenueOrderId>,
        instrument: &algo_mm_core::InstrumentId,
        side: Side,
    ) -> Result<&Order> {
        existing(&self.state, &self.params, id, venue_id, instrument, side)
    }
    fn send(
        &mut self,
        id: ClientOrderId,
        action: Action,
        call: CrystalCall,
        vault_call: CrystalVaultCall,
    ) -> Result<()> {
        let (data, action_count) = if self.vault {
            CrystalVaultCall::encode_batch(std::slice::from_ref(&vault_call))?
        } else {
            (
                call.encode(&self.params.market_address, self.deposited_balances)?,
                1,
            )
        };
        let hash = self.transport.send(data, action_count)?;
        if self
            .state
            .pending
            .insert(hash, vec![(id, action)])
            .is_some()
        {
            self.health = Some(error("duplicate Crystal transaction hash"));
            // The transaction has already been submitted. Do not report a safe
            // rejection to the order manager; check_health stops the runner.
        }
        Ok(())
    }
}

fn existing<'a>(
    state: &'a State,
    params: &CrystalMarketParams,
    id: &ClientOrderId,
    venue_id: &Option<VenueOrderId>,
    instrument: &algo_mm_core::InstrumentId,
    side: Side,
) -> Result<&'a Order> {
    if instrument != &params.instrument {
        return Err(error("Crystal instrument mismatch"));
    }
    let order = state
        .orders
        .get(id)
        .ok_or_else(|| error("unknown Crystal client order ID"))?;
    if !order.live || order.ioc || order.side != side {
        return Err(error("Crystal order is not live on this side"));
    }
    if venue_id
        .as_ref()
        .is_some_and(|v| v.as_str() != order.cloid.to_string())
    {
        return Err(error("Crystal venue order ID mismatch"));
    }
    if state
        .pending
        .values()
        .flatten()
        .any(|(pending, _)| pending == id)
    {
        return Err(error("Crystal order already has a pending action"));
    }
    Ok(order)
}

impl<T: CrystalTransport> ExecutionVenue for CrystalExecutionVenue<T> {
    fn submit(&mut self, request: SubmitOrderRequest) -> Result<()> {
        self.check_health()?;
        if request.instrument != self.params.instrument {
            return Err(error("Crystal instrument mismatch"));
        }
        if self.state.orders.contains_key(&request.client_order_id) {
            return Err(error("Crystal client order ID cannot be reused"));
        }
        let ioc = request.order_type == OrderType::Ioc || request.time_in_force == TimeInForce::Ioc;
        if self.vault && ioc {
            return Err(error("Crystal Vault execute does not support IOC orders"));
        }
        if ioc && request.post_only {
            return Err(error("IOC cannot be post-only"));
        }
        if !ioc && !request.post_only {
            return Err(error(
                "Crystal GTC requires post_only=true; use IOC for taking liquidity",
            ));
        }
        let price = self.params.raw_price(request.price)?;
        let base = self.params.raw_base(request.quantity)?;
        let cloid = if ioc {
            0
        } else {
            (0..1023)
                .map(|offset| 1 + (self.state.next_cloid - 1 + offset) % 1023)
                .find(|candidate| {
                    !self.state.orders.iter().any(|(id, order)| {
                        order.cloid == *candidate
                            && (order.live
                                || self
                                    .state
                                    .pending
                                    .values()
                                    .flatten()
                                    .any(|(pending, _)| pending == id))
                    })
                })
                .ok_or_else(|| error("all 1023 Crystal client order IDs are in use"))?
        };
        let size = if ioc {
            base
        } else {
            self.params.resting_size(request.side, price, base)?
        };
        let call = if ioc {
            CrystalCall::Ioc {
                side: request.side,
                price,
                base_size: base,
            }
        } else {
            CrystalCall::Limit {
                side: request.side,
                price,
                size,
                cloid,
            }
        };
        self.send(
            request.client_order_id.clone(),
            Action::Submit,
            call,
            CrystalVaultCall::Limit {
                side: request.side,
                price,
                size,
                cloid,
            },
        )?;
        if !ioc {
            self.state.next_cloid = 1 + cloid % 1023;
        }
        self.state.orders.insert(
            request.client_order_id,
            Order {
                cloid,
                side: request.side,
                raw_price: price,
                raw_size: size,
                remaining: request.quantity,
                live: false,
                ioc,
            },
        );
        Ok(())
    }
    fn cancel(&mut self, request: CancelOrderRequest) -> Result<()> {
        self.check_health()?;
        let cloid = self
            .existing(
                &request.client_order_id,
                &request.venue_order_id,
                &request.instrument,
                request.side,
            )?
            .cloid;
        self.send(
            request.client_order_id,
            Action::Cancel,
            CrystalCall::Cancel { cloid },
            CrystalVaultCall::Cancel { cloid },
        )
    }
    fn modify(&mut self, request: ModifyOrderRequest) -> Result<()> {
        self.check_health()?;
        let cloid = self
            .existing(
                &request.client_order_id,
                &request.venue_order_id,
                &request.instrument,
                request.side,
            )?
            .cloid;
        let price = self.params.raw_price(request.price)?;
        let base = self.params.raw_base(request.quantity)?;
        let size = self.params.resting_size(request.side, price, base)?;
        self.send(
            request.client_order_id,
            Action::Modify {
                price,
                size,
                quantity: request.quantity,
            },
            CrystalCall::Replace { cloid, price, size },
            CrystalVaultCall::Replace {
                side: request.side,
                cloid,
                price,
                size,
            },
        )
    }
    fn poll(&mut self) -> Vec<OrderEvent> {
        if self.health.is_some() {
            return Vec::new();
        }
        let receipts = match self.transport.poll() {
            Ok(v) => v,
            Err(e) => {
                self.health = Some(e);
                return Vec::new();
            }
        };
        let mut events = Vec::new();
        for receipt in receipts {
            let mut staged = self.state.clone();
            match apply(
                &mut staged,
                &self.params,
                &self.router,
                &self.owner,
                receipt,
            ) {
                Ok(new) => {
                    self.state = staged;
                    events.extend(new);
                }
                Err(e) => {
                    self.health = Some(e);
                    break;
                }
            }
        }
        events
    }
    fn check_health(&mut self) -> Result<()> {
        self.health.clone().map_or(Ok(()), Err)
    }
}

impl<V: ExecutionVenue> ExecutionVenue for GuardedCrystalExecutionVenue<V> {
    fn submit(&mut self, request: SubmitOrderRequest) -> Result<()> {
        self.check_order(
            "submit",
            &request.client_order_id,
            request.price,
            request.quantity,
        )?;
        self.inner.submit(request)
    }

    fn cancel(&mut self, request: CancelOrderRequest) -> Result<()> {
        self.inner.cancel(request)
    }

    fn send_batch(&mut self, requests: &[OrderRequest]) -> std::result::Result<(), BatchSendError> {
        for request in requests {
            match request {
                OrderRequest::Submit(request) => self.check_order(
                    "submit",
                    &request.client_order_id,
                    request.price,
                    request.quantity,
                ),
                OrderRequest::Modify(request) => self.check_order(
                    "modify",
                    &request.client_order_id,
                    request.price,
                    request.quantity,
                ),
                OrderRequest::Cancel(_) => Ok(()),
            }
            .map_err(BatchSendError::from)?;
        }
        self.inner.send_batch(requests)
    }

    fn modify(&mut self, request: ModifyOrderRequest) -> Result<()> {
        self.check_order(
            "modify",
            &request.client_order_id,
            request.price,
            request.quantity,
        )?;
        self.inner.modify(request)
    }

    fn poll(&mut self) -> Vec<OrderEvent> {
        self.inner.poll()
    }

    fn check_health(&mut self) -> Result<()> {
        self.inner.check_health()
    }
}

impl<T: CrystalTransport> CrystalVaultExecutionVenue<T> {
    pub fn new(
        transport: T,
        params: CrystalMarketParams,
        router: String,
        vault: String,
    ) -> Result<Self> {
        Ok(Self(CrystalExecutionVenue::new_vault(
            transport, params, router, vault,
        )?))
    }

    pub fn inner(&self) -> &CrystalExecutionVenue<T> {
        &self.0
    }

    pub fn inner_mut(&mut self) -> &mut CrystalExecutionVenue<T> {
        &mut self.0
    }

    fn send_requests(
        &mut self,
        requests: &[OrderRequest],
    ) -> std::result::Result<(), BatchSendError> {
        if requests.is_empty() {
            return Ok(());
        }
        let result = (|| -> Result<()> {
            self.0.check_health()?;
            let mut state = self.0.state.clone();
            let mut calls = Vec::new();
            let mut legs = Vec::new();
            for request in requests {
                if legs
                    .iter()
                    .any(|(id, _): &(ClientOrderId, Action)| id == request.client_order_id())
                {
                    return Err(error("duplicate Crystal client order ID in batch"));
                }
                match request {
                    OrderRequest::Submit(request) => {
                        if request.instrument != self.0.params.instrument {
                            return Err(error("Crystal instrument mismatch"));
                        }
                        if state.orders.contains_key(&request.client_order_id) {
                            return Err(error("Crystal client order ID cannot be reused"));
                        }
                        if request.order_type != OrderType::Limit
                            || request.time_in_force != TimeInForce::Gtc
                            || !request.post_only
                        {
                            return Err(error("Crystal Vault requires post-only GTC limit orders"));
                        }
                        let price = self.0.params.raw_price(request.price)?;
                        let base = self.0.params.raw_base(request.quantity)?;
                        let size = self.0.params.resting_size(request.side, price, base)?;
                        let cloid = (0..1023)
                            .map(|offset| 1 + (state.next_cloid - 1 + offset) % 1023)
                            .find(|candidate| {
                                !state.orders.iter().any(|(id, order)| {
                                    order.cloid == *candidate
                                        && (order.live
                                            || state
                                                .pending
                                                .values()
                                                .flatten()
                                                .any(|(pending, _)| pending == id))
                                })
                            })
                            .ok_or_else(|| error("all 1023 Crystal client order IDs are in use"))?;
                        calls.push(CrystalVaultCall::Limit {
                            side: request.side,
                            price,
                            size,
                            cloid,
                        });
                        legs.push((request.client_order_id.clone(), Action::Submit));
                        state.orders.insert(
                            request.client_order_id.clone(),
                            Order {
                                cloid,
                                side: request.side,
                                raw_price: price,
                                raw_size: size,
                                remaining: request.quantity,
                                live: false,
                                ioc: false,
                            },
                        );
                        state.next_cloid = 1 + cloid % 1023;
                    }
                    OrderRequest::Cancel(request) => {
                        let cloid = existing(
                            &state,
                            &self.0.params,
                            &request.client_order_id,
                            &request.venue_order_id,
                            &request.instrument,
                            request.side,
                        )?
                        .cloid;
                        calls.push(CrystalVaultCall::Cancel { cloid });
                        legs.push((request.client_order_id.clone(), Action::Cancel));
                    }
                    OrderRequest::Modify(request) => {
                        let cloid = existing(
                            &state,
                            &self.0.params,
                            &request.client_order_id,
                            &request.venue_order_id,
                            &request.instrument,
                            request.side,
                        )?
                        .cloid;
                        let price = self.0.params.raw_price(request.price)?;
                        let base = self.0.params.raw_base(request.quantity)?;
                        let size = self.0.params.resting_size(request.side, price, base)?;
                        calls.push(CrystalVaultCall::Replace {
                            side: request.side,
                            price,
                            size,
                            cloid,
                        });
                        legs.push((
                            request.client_order_id.clone(),
                            Action::Modify {
                                price,
                                size,
                                quantity: request.quantity,
                            },
                        ));
                    }
                }
            }
            let (data, action_count) = CrystalVaultCall::encode_batch(&calls)?;
            let hash = self.0.transport.send(data, action_count)?;
            if state.pending.insert(hash, legs).is_some() {
                self.0.health = Some(error("duplicate Crystal transaction hash"));
            }
            self.0.state = state;
            Ok(())
        })();
        result.map_err(BatchSendError::from)
    }
}

impl<T: CrystalTransport> ExecutionVenue for CrystalVaultExecutionVenue<T> {
    fn submit(&mut self, request: SubmitOrderRequest) -> Result<()> {
        self.0.submit(request)
    }

    fn cancel(&mut self, request: CancelOrderRequest) -> Result<()> {
        self.0.cancel(request)
    }

    fn send_batch(&mut self, requests: &[OrderRequest]) -> std::result::Result<(), BatchSendError> {
        self.send_requests(requests)
    }

    fn modify(&mut self, request: ModifyOrderRequest) -> Result<()> {
        self.0.modify(request)
    }

    fn poll(&mut self) -> Vec<OrderEvent> {
        self.0.poll()
    }

    fn check_health(&mut self) -> Result<()> {
        self.0.check_health()
    }
}
