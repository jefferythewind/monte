//! Executor contract balance reads for Uniswap v3 and v4 spot venues.

use crate::evm::EvmError;
use crate::evm::abi::{address_word, encode_call, word_to_u64};
use crate::evm::hex::{address_hex, parse_address};
use crate::evm::rpc::JsonRpc;
use crate::wallet_balances::WalletBalance;
use num_bigint::BigUint;

const NATIVE_DECIMALS: u32 = 18;
const MAX_TOKEN_DECIMALS: u8 = 77;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClmmBalanceSource {
    Univ3 {
        pool: String,
        executor: String,
    },
    Univ4 {
        currency0: String,
        currency1: String,
        executor: String,
    },
}

pub(crate) fn read_clmm_executor_balances(
    rpc: &JsonRpc,
    source: &ClmmBalanceSource,
) -> Result<Vec<WalletBalance>, EvmError> {
    match source {
        ClmmBalanceSource::Univ3 { pool, executor } => {
            let token0 = call_address(rpc, pool, "token0()")?;
            let token1 = call_address(rpc, pool, "token1()")?;
            read_pair_balances(rpc, &token0, &token1, executor)
        }
        ClmmBalanceSource::Univ4 {
            currency0,
            currency1,
            executor,
        } => read_pair_balances(rpc, currency0, currency1, executor),
    }
}

fn read_pair_balances(
    rpc: &JsonRpc,
    token0: &str,
    token1: &str,
    executor: &str,
) -> Result<Vec<WalletBalance>, EvmError> {
    let exec_word = address_word(&parse_address(executor)?);
    let mut balances = Vec::with_capacity(2);
    for token in [token0, token1] {
        if parse_address(token)? == [0; 20] {
            let wei = rpc.hex_u128("eth_getBalance", serde_json::json!([executor, "latest"]))?;
            balances.push(WalletBalance {
                asset: "MON".to_owned(),
                amount: format_decimal(BigUint::from(wei), NATIVE_DECIMALS),
                kind: "deposited".to_owned(),
            });
        } else {
            let raw = rpc.eth_call(token, &encode_call("balanceOf(address)", &[exec_word]))?;
            if raw.len() < 32 {
                return Err(EvmError::new(format!(
                    "balanceOf(address) on {token} returned short data ({} bytes)",
                    raw.len()
                )));
            }
            let decimals = read_decimals(rpc, token)?;
            let symbol = read_symbol(rpc, token).unwrap_or_else(|_| token.to_owned());
            let amount = BigUint::from_bytes_be(&raw[..32]);
            balances.push(WalletBalance {
                asset: symbol,
                amount: format_decimal(amount, decimals),
                kind: "deposited".to_owned(),
            });
        }
    }
    Ok(balances)
}

fn call_address(rpc: &JsonRpc, contract: &str, sig: &str) -> Result<String, EvmError> {
    let data = rpc.eth_call(contract, &encode_call(sig, &[]))?;
    if data.len() < 32 {
        return Err(EvmError::new(format!("{sig} returned short data")));
    }
    let addr: [u8; 20] = data[12..32].try_into().unwrap();
    Ok(address_hex(&addr))
}

fn read_decimals(rpc: &JsonRpc, token: &str) -> Result<u32, EvmError> {
    let data = rpc.eth_call(token, &encode_call("decimals()", &[]))?;
    if data.len() < 32 {
        return Err(EvmError::new("decimals() returned short data"));
    }
    if data[..31].iter().any(|&b| b != 0) || data[31] > MAX_TOKEN_DECIMALS {
        return Err(EvmError::new("decimals() value out of range"));
    }
    Ok(u32::from(data[31]))
}

fn read_symbol(rpc: &JsonRpc, token: &str) -> Result<String, EvmError> {
    let data = rpc.eth_call(token, &encode_call("symbol()", &[]))?;
    if data.len() >= 64 {
        if let Some(offset) = word_to_u64(&data[0..32]).map(|v| v as usize) {
            if offset >= 32
                && offset.is_multiple_of(32)
                && let Some(len_end) = offset.checked_add(32)
                && len_end <= data.len()
                && let Some(len) = word_to_u64(&data[offset..len_end]).map(|v| v as usize)
                && let Some(str_end) = len_end.checked_add(len)
                && let Some(slice) = data.get(len_end..str_end)
                && let Ok(s) = std::str::from_utf8(slice)
            {
                return Ok(s.trim_end_matches('\0').to_owned());
            }
        }
    }
    if data.len() == 32 {
        if let Ok(s) = std::str::from_utf8(&data) {
            return Ok(s.trim_end_matches('\0').to_owned());
        }
    }
    Err(EvmError::new("unreadable symbol()"))
}

fn format_decimal(amount: BigUint, decimals: u32) -> String {
    let s = amount.to_string();
    let d = decimals as usize;
    if d == 0 {
        return s;
    }
    let (whole, frac) = if s.len() <= d {
        ("0".to_owned(), format!("{}{s}", "0".repeat(d - s.len())))
    } else {
        let split = s.len() - d;
        (s[..split].to_owned(), s[split..].to_owned())
    };
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        whole
    } else {
        format!("{whole}.{frac}")
    }
}
