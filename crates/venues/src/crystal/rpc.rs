use super::abi::{address, call, read_uint, signature, uint};
use super::events::{FILL, ORDERS, TRADE};
use super::{
    CrystalLog, CrystalMarketParams, CrystalReceipt, CrystalTransport, MONAD_CHAIN_ID, Result,
    error,
};
use crate::kuru::{Eip1559Transaction, EvmLocalSigner};
use algo_mm_execution::ExecutionError;
use serde_json::{Value, json};
use sha3::{Digest, Keccak256};
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::time::{Duration, Instant};

/// Private keys are supplied explicitly; this type deliberately has no Debug.
pub struct CrystalRpcConfig {
    pub rpc_url: String,
    pub private_key_hex: String,
    pub router_address: String,
    pub confirmations: u64,
    pub gas_limit_cap: u64,
    pub max_fee_per_gas: u128,
    pub max_priority_fee_per_gas: u128,
    pub pending_timeout: Duration,
}

impl CrystalRpcConfig {
    pub fn from_env(router_address: impl Into<String>) -> Result<Self> {
        let parse = |name: &'static str| {
            env::var(name)
                .map_err(|_| error(format!("missing {name}")))?
                .parse::<u128>()
                .map_err(|_| error(format!("invalid {name}")))
        };
        Ok(Self {
            rpc_url: env::var("CRYSTAL_RPC_HTTP_URL")
                .or_else(|_| env::var("CRYSTAL_RPC_URL"))
                .or_else(|_| env::var("RPC_URL"))
                .map_err(|_| error("missing CRYSTAL_RPC_HTTP_URL, CRYSTAL_RPC_URL, or RPC_URL"))?,
            private_key_hex: env::var("CRYSTAL_PRIVATE_KEY")
                .map_err(|_| error("missing CRYSTAL_PRIVATE_KEY"))?,
            router_address: router_address.into(),
            confirmations: env::var("CRYSTAL_CONFIRMATIONS")
                .map(|_| parse("CRYSTAL_CONFIRMATIONS"))
                .unwrap_or(Ok(10))?
                .try_into()
                .map_err(|_| error("invalid CRYSTAL_CONFIRMATIONS"))?,
            gas_limit_cap: env::var("CRYSTAL_GAS_LIMIT_CAP")
                .map(|_| parse("CRYSTAL_GAS_LIMIT_CAP"))
                .unwrap_or(Ok(1_000_000))?
                .try_into()
                .map_err(|_| error("invalid CRYSTAL_GAS_LIMIT_CAP"))?,
            max_fee_per_gas: parse("CRYSTAL_MAX_FEE_PER_GAS_WEI")?,
            max_priority_fee_per_gas: env::var("CRYSTAL_PRIORITY_FEE_PER_GAS_WEI")
                .map(|_| parse("CRYSTAL_PRIORITY_FEE_PER_GAS_WEI"))
                .unwrap_or(Ok(0))?,
            pending_timeout: Duration::from_secs(
                env::var("CRYSTAL_PENDING_TIMEOUT_SECONDS")
                    .map(|_| parse("CRYSTAL_PENDING_TIMEOUT_SECONDS"))
                    .unwrap_or(Ok(120))?
                    .try_into()
                    .map_err(|_| error("invalid CRYSTAL_PENDING_TIMEOUT_SECONDS"))?,
            ),
        })
    }
}

#[derive(Clone)]
struct Pending {
    submitted: Instant,
}

pub struct CrystalRpcTransport {
    http: reqwest::blocking::Client,
    config: CrystalRpcConfig,
    signer: EvmLocalSigner,
    market: String,
    target: String,
    owner: String,
    next_nonce: u64,
    next_block: u64,
    anchor: Option<(u64, String)>,
    pending: HashMap<String, Pending>,
    uncertain_send: Option<String>,
    estimate_gas_next: bool,
    nonce_stale: bool,
}

impl CrystalRpcTransport {
    /// Checks chain, market metadata, token decimals, and existing cloid orders.
    /// Does not approve tokens, deposit, or submit any transaction.
    pub fn new(config: CrystalRpcConfig, params: &CrystalMarketParams) -> Result<Self> {
        Self::new_with_vault(config, params, None)
    }

    pub fn new_vault(
        config: CrystalRpcConfig,
        params: &CrystalMarketParams,
        vault: String,
    ) -> Result<Self> {
        Self::new_with_vault(config, params, Some(vault))
    }

    fn new_with_vault(
        config: CrystalRpcConfig,
        params: &CrystalMarketParams,
        vault: Option<String>,
    ) -> Result<Self> {
        params.validate()?;
        address(&config.router_address)?;
        if let Some(vault) = &vault {
            address(vault)?;
        }
        if config.confirmations == 0
            || config.gas_limit_cap == 0
            || config.max_fee_per_gas == 0
            || config.max_priority_fee_per_gas > config.max_fee_per_gas
            || config.pending_timeout.is_zero()
        {
            return Err(error("invalid Crystal RPC limits"));
        }
        let signer = EvmLocalSigner::from_private_key_hex(&config.private_key_hex)
            .map_err(|_| error("invalid EVM signing key"))?;
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| error("cannot build Crystal RPC client"))?;
        let signer_address = signer.address_hex();
        let mut client = Self {
            http,
            target: config.router_address.clone(),
            owner: signer_address,
            config,
            signer,
            market: params.market_address.clone(),
            next_nonce: 0,
            next_block: 0,
            anchor: None,
            pending: HashMap::new(),
            uncertain_send: None,
            estimate_gas_next: false,
            nonce_stale: false,
        };
        if client.number("eth_chainId", json!([]))? != MONAD_CHAIN_ID {
            return Err(error("Crystal RPC is not Monad mainnet (143)"));
        }
        client.validate_market(params)?;
        if let Some(vault) = vault {
            let value = client.eth_call_to(&vault, call("owner()", &[]))?;
            if value.len() != 32 {
                return Err(error("invalid Crystal Vault owner response"));
            }
            let owner = format!("0x{}", hex::encode(&value[12..]));
            if !owner.eq_ignore_ascii_case(&client.address()) {
                return Err(error("Crystal Vault signer is not the vault owner"));
            }
            let value = client.eth_call_to(&vault, call("crystal()", &[]))?;
            if value.len() != 32 {
                return Err(error("invalid Crystal Vault crystal response"));
            }
            let crystal = format!("0x{}", hex::encode(&value[12..]));
            if !crystal.eq_ignore_ascii_case(&client.config.router_address) {
                return Err(error("Crystal Vault points to a different router"));
            }
            let value = client.eth_call_to(&vault, call("market()", &[]))?;
            if value.len() != 32 {
                return Err(error("invalid Crystal Vault market response"));
            }
            let market = format!("0x{}", hex::encode(&value[12..]));
            if !market.eq_ignore_ascii_case(&client.market) {
                return Err(error("Crystal Vault points to a different market"));
            }
            if read_uint(&client.eth_call_to(&vault, call("closed()", &[]))?)? != 0 {
                return Err(error("Crystal Vault is closed"));
            }
            client.target = vault.clone();
            client.owner = vault;
        }
        let owner = client.owner.clone();
        let user = client.eth_call(call("addressToUserId(address)", &[address(&owner)?]))?;
        let user_id = read_uint(&user)?;
        if user_id != 0 {
            let data = client.eth_call(call(
                "getAllOrdersByCloid(address,uint256)",
                &[address(&owner)?, uint(1024)],
            ))?;
            let offset = data
                .get(..32)
                .ok_or_else(|| error("invalid existing-order response"))?;
            let offset = usize::try_from(read_uint(offset)?)
                .map_err(|_| error("invalid existing-order offset"))?;
            let length = data
                .get(
                    offset
                        ..offset
                            .checked_add(32)
                            .ok_or_else(|| error("ABI overflow"))?,
                )
                .ok_or_else(|| error("invalid existing-order list"))?;
            if read_uint(length)? != 0 {
                return Err(error(
                    "Crystal account has existing cloid orders; reconcile them before starting",
                ));
            }
        }
        client.next_nonce = client.number("eth_getTransactionCount", json!([owner, "pending"]))?;
        if client.next_nonce
            != client.number(
                "eth_getTransactionCount",
                json!([client.address(), "latest"]),
            )?
        {
            return Err(error(
                "Crystal account has pending transactions; reconcile them before starting",
            ));
        }
        let head = client.number("eth_blockNumber", json!([]))?;
        // Start after the startup head. Replaying older fills could collide with
        // newly allocated cloIds even though those old orders are now closed.
        let block = head;
        let header = client.rpc(
            "eth_getBlockByNumber",
            json!([format!("0x{block:x}"), false]),
        )?;
        client.anchor = Some((block, string(&header, "hash")?.to_owned()));
        client.next_block = block
            .checked_add(1)
            .ok_or_else(|| error("block overflow"))?;
        Ok(client)
    }
    pub fn address(&self) -> String {
        self.signer.address_hex()
    }

    pub fn vault_balances(&self) -> Result<[u128; 4]> {
        let data = self.eth_call_to(&self.target, call("getBalances()", &[]))?;
        if data.len() != 4 * 32 {
            return Err(error("invalid Crystal Vault balances response"));
        }
        Ok([
            read_uint(&data[..32])?,
            read_uint(&data[32..64])?,
            read_uint(&data[64..96])?,
            read_uint(&data[96..])?,
        ])
    }

    fn validate_market(&self, params: &CrystalMarketParams) -> Result<()> {
        let data = self.eth_call(call("getMarket(address)", &[address(&self.market)?]))?;
        if data.len() != 14 * 32 {
            return Err(error("Crystal getMarket ABI mismatch"));
        }
        let words: Vec<_> = data.chunks_exact(32).collect();
        for (i, value) in [
            (2, params.market_type as u128),
            (5, params.scale_factor),
            (6, params.tick_size),
            (7, params.max_price),
            (8, params.min_size),
        ] {
            if read_uint(words[i])? != value {
                return Err(error("Crystal market parameters differ from chain"));
            }
        }
        for (i, decimals) in [(0, params.quote_decimals), (1, params.base_decimals)] {
            let token = format!("0x{}", hex::encode(&words[i][12..]));
            let value = self.rpc("eth_call",json!([{"to":token,"data":format!("0x{}",hex::encode(call("decimals()",&[])))},"latest"]))?;
            let raw = hex_data(
                value
                    .as_str()
                    .ok_or_else(|| error("invalid decimals response"))?,
            )?;
            if read_uint(&raw)? != decimals as u128 {
                return Err(error("Crystal token decimals differ from chain"));
            }
        }
        Ok(())
    }
    fn eth_call(&self, data: Vec<u8>) -> Result<Vec<u8>> {
        self.eth_call_to(&self.config.router_address, data)
    }
    fn eth_call_to(&self, target: &str, data: Vec<u8>) -> Result<Vec<u8>> {
        let result = self.rpc(
            "eth_call",
            json!([{"to":target,"data":format!("0x{}",hex::encode(data))},"latest"]),
        )?;
        hex_data(
            result
                .as_str()
                .ok_or_else(|| error("invalid eth_call result"))?,
        )
    }
    fn number(&self, method: &str, params: Value) -> Result<u64> {
        parse_u64(
            self.rpc(method, params)?
                .as_str()
                .ok_or_else(|| error("invalid RPC number"))?,
        )
    }
    fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        let response = self
            .http
            .post(&self.config.rpc_url)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .send()
            .map_err(|_| error(format!("Crystal RPC {method} request failed")))?;
        if !response.status().is_success() {
            return Err(error(format!(
                "Crystal RPC {method} HTTP {}",
                response.status()
            )));
        }
        let value: Value = response
            .json()
            .map_err(|_| error("invalid Crystal RPC response"))?;
        if !value["error"].is_null() {
            return Err(error(format!("Crystal RPC {method}: {}", value["error"])));
        }
        value
            .get("result")
            .cloned()
            .ok_or_else(|| error("Crystal RPC result missing"))
    }
}

impl CrystalTransport for CrystalRpcTransport {
    fn send(&mut self, data: Vec<u8>, action_count: usize) -> Result<String> {
        if self.uncertain_send.is_some() {
            return Err(error(
                "previous Crystal broadcast is uncertain; reconcile before sending again",
            ));
        }
        if self.nonce_stale {
            self.next_nonce = self.number(
                "eth_getTransactionCount",
                json!([self.address(), "pending"]),
            )?;
            self.nonce_stale = false;
        }
        let nonce = self.next_nonce;
        let next_nonce = nonce
            .checked_add(1)
            .ok_or_else(|| error("nonce overflow"))?;
        if action_count == 0 {
            return Err(error("Crystal transaction has no actions"));
        }
        let gas_limit = if self.estimate_gas_next {
            let gas = self.number(
                "eth_estimateGas",
                json!([{
                    "from":self.address(),"to":self.target,"data":format!("0x{}",hex::encode(&data)),
                    "value":"0x0","maxFeePerGas":format!("0x{:x}",self.config.max_fee_per_gas),
                    "maxPriorityFeePerGas":format!("0x{:x}",self.config.max_priority_fee_per_gas)
                }]),
            )?;
            gas.checked_add(50_000)
                .ok_or_else(|| error("gas overflow"))?
        } else {
            u64::try_from(action_count / 2)
                .ok()
                .and_then(|actions| actions.checked_mul(50_000))
                .and_then(|gas| gas.checked_add(200_000))
                .ok_or_else(|| error("gas overflow"))?
        };
        if gas_limit > self.config.gas_limit_cap {
            return Err(error("Crystal gas limit exceeds configured cap"));
        }
        self.estimate_gas_next = false;
        let word = address(&self.target)?;
        let transaction = Eip1559Transaction {
            chain_id: MONAD_CHAIN_ID,
            nonce,
            max_priority_fee_per_gas: self.config.max_priority_fee_per_gas,
            max_fee_per_gas: self.config.max_fee_per_gas,
            gas_limit,
            to: word[12..].try_into().unwrap(),
            value: 0,
            data,
        };
        let signed = self
            .signer
            .sign_eip1559(&transaction)
            .map_err(|_| error("Crystal transaction signing failed"))?;
        let hash = format!("0x{}", hex::encode(Keccak256::digest(&signed)));
        // Once broadcast starts, failure is ambiguous. Reserve the nonce and
        // keep the local hash instead of issuing a false order rejection.
        self.next_nonce = next_nonce;
        self.pending.insert(
            hash.clone(),
            Pending {
                submitted: Instant::now(),
            },
        );
        let result = self.rpc(
            "eth_sendRawTransactionSync",
            json!([format!("0x{}", hex::encode(signed))]),
        );
        if result.as_ref().is_err_and(is_nonce_error) {
            self.pending.remove(&hash);
            self.next_nonce = nonce;
            self.nonce_stale = true;
            self.estimate_gas_next = true;
            return Err(error(result.unwrap_err().to_string()));
        }
        let accepted = result.as_ref().is_ok_and(|value| {
            value
                .as_str()
                .is_some_and(|value| value.eq_ignore_ascii_case(&hash))
                || value
                    .get("transactionHash")
                    .and_then(Value::as_str)
                    .is_some_and(|value| value.eq_ignore_ascii_case(&hash))
        });
        if result
            .as_ref()
            .ok()
            .and_then(|value| value.get("status"))
            .and_then(Value::as_str)
            .and_then(|value| parse_u64(value).ok())
            == Some(0)
        {
            self.estimate_gas_next = true;
        }
        if !accepted {
            self.uncertain_send = Some(hash.clone());
            self.estimate_gas_next = true;
        }
        Ok(hash)
    }

    fn poll(&mut self) -> Result<Vec<CrystalReceipt>> {
        if let Some((block, hash)) = &self.anchor {
            let header = self.rpc(
                "eth_getBlockByNumber",
                json!([format!("0x{block:x}"), false]),
            )?;
            if string(&header, "hash")? != hash {
                return Err(error(
                    "Crystal confirmed chain reorganization; reconciliation required",
                ));
            }
        }
        let head = self.number("eth_blockNumber", json!([]))?;
        let safe = head
            .checked_sub(self.config.confirmations)
            .ok_or_else(|| error("not enough confirmed blocks"))?;
        let mut pending_by_block: HashMap<u64, Vec<Value>> = HashMap::new();
        for (hash, pending) in &self.pending {
            let receipt = self.rpc("eth_getTransactionReceipt", json!([hash]))?;
            if receipt.is_null() {
                if pending.submitted.elapsed() > self.config.pending_timeout {
                    return Err(error(
                        "Crystal pending transaction timed out; reconcile nonce and receipt before restart",
                    ));
                }
            } else {
                if !string(&receipt, "transactionHash")?.eq_ignore_ascii_case(hash) {
                    return Err(error("Crystal receipt transaction hash mismatch"));
                }
                let block = parse_u64(string(&receipt, "blockNumber")?)?;
                if block < self.next_block {
                    return Err(error(
                        "late Crystal receipt behind event cursor; reconciliation required",
                    ));
                }
                pending_by_block.entry(block).or_default().push(receipt);
            }
        }
        let stop = safe.min(self.next_block.saturating_add(31));
        let mut output = Vec::new();
        let mut anchor = self.anchor.clone();
        for block in self.next_block..=stop {
            let header = self.rpc(
                "eth_getBlockByNumber",
                json!([format!("0x{block:x}"), false]),
            )?;
            let hash = string(&header, "hash")?;
            if let Some((_, prev)) = &anchor {
                if string(&header, "parentHash")? != prev {
                    return Err(error("Crystal block parent mismatch"));
                }
            }
            let timestamp = parse_u64(string(&header, "timestamp")?)?
                .checked_mul(1_000_000_000)
                .ok_or_else(|| error("timestamp overflow"))?;
            let topics: Vec<_> = [ORDERS, FILL, TRADE]
                .iter()
                .map(|s| format!("0x{}", hex::encode(signature(s))))
                .collect();
            let logs = self.rpc("eth_getLogs",json!([{"address":self.config.router_address,"blockHash":hash,"topics":[topics,
                format!("0x{}",hex::encode(address(&self.market)?)),format!("0x{}",hex::encode(address(&self.owner)?))]}]))?;
            let mut transactions: BTreeMap<u64, CrystalReceipt> = BTreeMap::new();
            for log in logs
                .as_array()
                .ok_or_else(|| error("invalid Crystal logs result"))?
            {
                if string(log, "blockHash")? != hash {
                    return Err(error("Crystal log block mismatch"));
                }
                let position = parse_u64(string(log, "transactionIndex")?)?;
                let tx = string(log, "transactionHash")?.to_owned();
                let entry = transactions
                    .entry(position)
                    .or_insert_with(|| CrystalReceipt {
                        transaction_hash: tx.clone(),
                        timestamp,
                        success: true,
                        logs: Vec::new(),
                    });
                if entry.transaction_hash != tx {
                    return Err(error("Crystal transaction index mismatch"));
                }
                entry.logs.push(
                    serde_json::from_value(log.clone())
                        .map_err(|_| error("invalid Crystal log"))?,
                );
            }
            for receipt in pending_by_block.remove(&block).unwrap_or_default() {
                if string(&receipt, "blockHash")? != hash {
                    return Err(error("Crystal receipt block mismatch"));
                }
                let position = parse_u64(string(&receipt, "transactionIndex")?)?;
                let status = parse_u64(string(&receipt, "status")?)?;
                if status > 1 {
                    return Err(error("invalid Crystal receipt status"));
                }
                let logs: Vec<CrystalLog> = serde_json::from_value(receipt["logs"].clone())
                    .map_err(|_| error("invalid receipt logs"))?;
                transactions.insert(
                    position,
                    CrystalReceipt {
                        transaction_hash: string(&receipt, "transactionHash")?.to_owned(),
                        timestamp,
                        success: status == 1,
                        logs,
                    },
                );
            }
            for (_, mut receipt) in transactions {
                receipt
                    .logs
                    .sort_by_key(|l| parse_u64(&l.log_index).unwrap_or(u64::MAX));
                output.push(receipt);
            }
            anchor = Some((block, hash.to_owned()));
        }
        // Do not advance any cursor or drop pending hashes until the full poll
        // succeeds. This permits retries without losing earlier blocks.
        for receipt in &output {
            if !receipt.success {
                self.estimate_gas_next = true;
            }
            self.pending.remove(&receipt.transaction_hash);
            if self.uncertain_send.as_ref() == Some(&receipt.transaction_hash) {
                self.uncertain_send = None;
            }
        }
        self.anchor = anchor;
        if stop >= self.next_block {
            self.next_block = stop.checked_add(1).ok_or_else(|| error("block overflow"))?;
        }
        Ok(output)
    }
}

fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| error(format!("RPC field {key} missing")))
}
fn parse_u64(value: &str) -> Result<u64> {
    u64::from_str_radix(
        value
            .strip_prefix("0x")
            .ok_or_else(|| error("RPC integer needs 0x"))?,
        16,
    )
    .map_err(|_| error("invalid RPC integer"))
}
fn hex_data(value: &str) -> Result<Vec<u8>> {
    hex::decode(
        value
            .strip_prefix("0x")
            .ok_or_else(|| error("RPC data needs 0x"))?,
    )
    .map_err(|_| error("invalid RPC hex"))
}

fn is_nonce_error(error: &ExecutionError) -> bool {
    let message = error.to_string().to_ascii_lowercase();
    message.contains("nonce too low")
        || message.contains("nonce too high")
        || message.contains("invalid nonce")
        || message.contains("incorrect nonce")
        || message.contains("nonce has already been used")
}

#[cfg(test)]
mod tests;
