use alloy_consensus::Header;
use alloy_primitives::{Address, B256, Bytes, Log, U256};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecord {
    pub balance: U256,
    pub nonce: u64,
    pub code_hash: B256,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredBlock {
    pub header: Header,
    pub tx_hashes: Vec<B256>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredTx {
    pub hash: B256,
    pub raw: Bytes,
    pub sender: Address,
    pub block_number: u64,
    pub block_hash: B256,
    pub tx_index: u64,
}

#[derive(Debug, Clone, Default)]
pub struct StateDiff {
    pub account_upserts: Vec<(Address, AccountRecord)>,
    pub account_deletes: Vec<Address>,
    pub code_upserts: Vec<(B256, Bytes)>,
    pub slot_upserts: Vec<(Address, U256, U256)>,
    pub slot_deletes: Vec<(Address, U256)>,
    pub storage_wipes: Vec<Address>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredReceipt {
    pub tx_hash: B256,
    pub tx_index: u64,
    pub block_number: u64,
    pub block_hash: B256,
    pub from: Address,
    pub to: Option<Address>,
    pub contract_address: Option<Address>,
    pub status: bool,
    pub gas_used: u64,
    pub cumulative_gas_used: u64,
    pub logs: Vec<Log>,
}
