use alloy_consensus::TxEnvelope;
use alloy_consensus::transaction::{SignerRecoverable, Transaction};
use alloy_eips::eip2718::Decodable2718;
use alloy_primitives::{Address, B256, Bytes, Log, TxKind, U256, keccak256};
use revm::context::result::{ExecutionResult, ResultAndState};
use revm::context::{BlockEnv, TxEnv};
use revm::primitives::hardfork::SpecId;
use revm::state::EvmState;
use revm::{Context, ExecuteEvm, MainBuilder, MainContext};

use crate::error::ExecutionError;
use crate::evm::db::StateDb;
use crate::evm::overlay::{BlockOverlay, OverlayDb};
use crate::storage::Storage;
use crate::storage::types::StateDiff;

#[derive(Debug, Clone)]
pub struct BlockContext {
    pub number: u64,
    pub timestamp: u64,
    pub beneficiary: Address,
    pub gas_limit: u64,
    pub basefee: u64,
}

#[derive(Debug, Clone)]
pub struct Execution {
    pub tx_hash: B256,
    pub sender: Address,
    pub to: Option<Address>,
    pub contract_address: Option<Address>,
    pub status: bool,
    pub gas_used: u64,
    pub logs: Vec<Log>,
}

#[derive(Debug, Clone)]
pub struct Included {
    pub raw: Bytes,
    pub execution: Execution,
}

pub struct BlockExecution {
    pub included: Vec<Included>,
    pub diff: StateDiff,
}

pub fn validate(raw: &Bytes) -> Result<B256, ExecutionError> {
    let envelope = TxEnvelope::decode_2718(&mut raw.as_ref())
        .map_err(|e| ExecutionError::Decode(e.to_string()))?;
    envelope
        .recover_signer()
        .map_err(|e| ExecutionError::Recovery(e.to_string()))?;
    Ok(keccak256(raw))
}

pub fn execute(
    storage: &Storage,
    raw: &Bytes,
    ctx: &BlockContext,
    chain_id: u64,
) -> Result<(Execution, StateDiff), ExecutionError> {
    let mut overlay = BlockOverlay::new();
    let (execution, state) = execute_over(storage, &overlay, raw, ctx, chain_id)?;
    overlay.merge(state);
    Ok((execution, overlay.into_diff()))
}

pub fn execute_block(
    storage: &Storage,
    txs: Vec<Bytes>,
    ctx: &BlockContext,
    chain_id: u64,
) -> BlockExecution {
    let mut overlay = BlockOverlay::new();
    let mut included = Vec::new();

    for raw in txs {
        match execute_over(storage, &overlay, &raw, ctx, chain_id) {
            Ok((execution, state)) => {
                overlay.merge(state);
                included.push(Included { raw, execution });
            }
            Err(err) => {
                tracing::warn!(error = %err, "dropping invalid transaction from block");
            }
        }
    }

    BlockExecution {
        included,
        diff: overlay.into_diff(),
    }
}

fn execute_over(
    storage: &Storage,
    overlay: &BlockOverlay,
    raw: &Bytes,
    ctx: &BlockContext,
    chain_id: u64,
) -> Result<(Execution, EvmState), ExecutionError> {
    let envelope = TxEnvelope::decode_2718(&mut raw.as_ref())
        .map_err(|e| ExecutionError::Decode(e.to_string()))?;
    let sender = envelope
        .recover_signer()
        .map_err(|e| ExecutionError::Recovery(e.to_string()))?;
    let tx_hash = keccak256(raw);

    let tx_env = build_tx_env(&envelope, sender);
    let mut evm = Context::mainnet()
        .with_db(OverlayDb::new(storage, overlay))
        .modify_cfg_chained(|cfg| {
            cfg.chain_id = chain_id;
            cfg.spec = SpecId::CANCUN;
        })
        .build_mainnet();
    evm.set_block(build_block_env(ctx));

    let ResultAndState { result, state } = evm
        .transact(tx_env)
        .map_err(|e| ExecutionError::Evm(e.to_string()))?;

    let to = match envelope.kind() {
        TxKind::Call(addr) => Some(addr),
        TxKind::Create => None,
    };

    let execution = Execution {
        tx_hash,
        sender,
        to,
        contract_address: result.created_address(),
        status: result.is_success(),
        gas_used: result.tx_gas_used(),
        logs: result.logs().to_vec(),
    };
    Ok((execution, state))
}

pub fn call(
    storage: &Storage,
    tx_env: TxEnv,
    ctx: &BlockContext,
    chain_id: u64,
) -> Result<Bytes, ExecutionError> {
    let mut evm = Context::mainnet()
        .with_db(StateDb::new(storage))
        .modify_cfg_chained(|cfg| {
            cfg.chain_id = chain_id;
            cfg.spec = SpecId::CANCUN;
            cfg.disable_nonce_check = true;
            cfg.disable_base_fee = true;
        })
        .build_mainnet();
    evm.set_block(build_block_env(ctx));

    let ResultAndState { result, .. } = evm
        .transact(tx_env)
        .map_err(|e| ExecutionError::Evm(e.to_string()))?;

    match result {
        ExecutionResult::Success { output, .. } => Ok(output.into_data()),
        ExecutionResult::Revert { output, .. } => Err(ExecutionError::Reverted(output)),
        ExecutionResult::Halt { reason, .. } => Err(ExecutionError::Halted(format!("{reason:?}"))),
    }
}

pub fn estimate_gas(
    storage: &Storage,
    tx_env: TxEnv,
    ctx: &BlockContext,
    chain_id: u64,
) -> Result<u64, ExecutionError> {
    let mut evm = Context::mainnet()
        .with_db(StateDb::new(storage))
        .modify_cfg_chained(|cfg| {
            cfg.chain_id = chain_id;
            cfg.spec = SpecId::CANCUN;
            cfg.disable_nonce_check = true;
            cfg.disable_base_fee = true;
        })
        .build_mainnet();
    evm.set_block(build_block_env(ctx));

    let ResultAndState { result, .. } = evm
        .transact(tx_env)
        .map_err(|e| ExecutionError::Evm(e.to_string()))?;

    let gas_used = result.tx_gas_used();
    match result {
        ExecutionResult::Success { .. } => Ok(gas_used),
        ExecutionResult::Revert { output, .. } => Err(ExecutionError::Reverted(output)),
        ExecutionResult::Halt { reason, .. } => Err(ExecutionError::Halted(format!("{reason:?}"))),
    }
}

fn build_tx_env(envelope: &TxEnvelope, sender: Address) -> TxEnv {
    TxEnv::builder()
        .caller(sender)
        .gas_limit(envelope.gas_limit())
        .gas_price(envelope.max_fee_per_gas())
        .gas_priority_fee(envelope.max_priority_fee_per_gas())
        .kind(envelope.kind())
        .value(envelope.value())
        .data(envelope.input().clone())
        .nonce(envelope.nonce())
        .chain_id(envelope.chain_id())
        .build_fill()
}

fn build_block_env(ctx: &BlockContext) -> BlockEnv {
    BlockEnv {
        number: U256::from(ctx.number),
        beneficiary: ctx.beneficiary,
        timestamp: U256::from(ctx.timestamp),
        gas_limit: ctx.gas_limit,
        basefee: ctx.basefee,
        difficulty: U256::ZERO,
        prevrandao: Some(B256::ZERO),
        ..Default::default()
    }
}
