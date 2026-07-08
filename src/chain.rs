use std::collections::BTreeMap;
use std::sync::Arc;

use alloy_consensus::proofs::{
    calculate_receipt_root, calculate_transaction_root, state_root_unhashed, storage_root_unhashed,
};
use alloy_consensus::{EMPTY_ROOT_HASH, Eip658Value, Header, Receipt, ReceiptEnvelope, TxEnvelope};
use alloy_eips::eip1559::{BaseFeeParams, calc_next_block_base_fee};
use alloy_eips::eip2718::Decodable2718;
use alloy_primitives::{Address, B256, Bytes, Log, U256, address};
use alloy_trie::TrieAccount;
use revm::primitives::KECCAK_EMPTY;

use crate::error::NodeError;
use crate::evm::executor::{self, BlockContext, Included};
use crate::storage::Storage;
use crate::storage::types::{AccountRecord, StateDiff, StoredBlock, StoredReceipt, StoredTx};

pub const CHAIN_ID: u64 = 1337;

pub const BLOCK_GAS_LIMIT: u64 = 30_000_000;

pub const COINBASE: Address = address!("0000000000000000000000000000000000000000");

const GENESIS_TIMESTAMP: u64 = 1_700_000_000;

const INITIAL_BASE_FEE: u64 = 1_000_000_000;

pub const DEV_ACCOUNTS: [Address; 3] = [
    address!("f39fd6e51aad88f6f4ce6ab8827279cfffb92266"),
    address!("70997970c51812dc3a010c7d01b50e0d17dc79c8"),
    address!("3c44cdddb6a900fa2b585dd299e03d12fa4293bc"),
];

fn genesis_balance() -> U256 {
    U256::from(10_000u64) * U256::from(1_000_000_000_000_000_000u128)
}

pub struct Chain {
    storage: Arc<Storage>,
}

impl Chain {
    pub fn open(storage: Arc<Storage>) -> Result<Self, NodeError> {
        let chain = Self { storage };
        chain.init_genesis()?;
        Ok(chain)
    }

    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    fn init_genesis(&self) -> Result<(), NodeError> {
        if self.storage.latest_block_number()?.is_some() {
            return Ok(());
        }

        for address in DEV_ACCOUNTS {
            self.storage.put_account(
                &address,
                &AccountRecord {
                    balance: genesis_balance(),
                    nonce: 0,
                    code_hash: KECCAK_EMPTY,
                },
            )?;
        }

        let state_root = state_root_after(&self.storage, &StateDiff::default())?;

        let header = Header {
            number: 0,
            timestamp: GENESIS_TIMESTAMP,
            gas_limit: BLOCK_GAS_LIMIT,
            beneficiary: COINBASE,
            state_root,
            base_fee_per_gas: Some(INITIAL_BASE_FEE),
            ..Default::default()
        };
        self.storage.put_block(&StoredBlock {
            header,
            tx_hashes: vec![],
        })?;
        self.storage.flush()?;
        Ok(())
    }

    pub fn mine_transaction(&self, raw: Bytes) -> Result<B256, NodeError> {
        let parent = self.tip()?;
        let ctx = self.next_context(&parent);

        let (execution, diff) = executor::execute(&self.storage, &raw, &ctx, CHAIN_ID)?;
        let sealed = self.seal(&parent, &ctx, vec![Included { raw, execution }], diff)?;

        Ok(sealed.tx_hashes[0])
    }

    pub fn seal_block(&self, txs: Vec<Bytes>) -> Result<SealedBlock, NodeError> {
        let parent = self.tip()?;
        let ctx = self.next_context(&parent);
        let executor::BlockExecution { included, diff } =
            executor::execute_block(&self.storage, txs, &ctx, CHAIN_ID);
        self.seal(&parent, &ctx, included, diff)
    }

    fn next_context(&self, parent: &StoredBlock) -> BlockContext {
        let basefee = calc_next_block_base_fee(
            parent.header.gas_used,
            parent.header.gas_limit,
            parent.header.base_fee_per_gas.unwrap_or(INITIAL_BASE_FEE),
            BaseFeeParams::ethereum(),
        );
        BlockContext {
            number: parent.header.number + 1,
            timestamp: parent.header.timestamp + 1,
            beneficiary: COINBASE,
            gas_limit: BLOCK_GAS_LIMIT,
            basefee,
        }
    }

    fn seal(
        &self,
        parent: &StoredBlock,
        ctx: &BlockContext,
        included: Vec<Included>,
        diff: StateDiff,
    ) -> Result<SealedBlock, NodeError> {
        let number = ctx.number;

        let raws: Vec<Bytes> = included.iter().map(|inc| inc.raw.clone()).collect();
        let transactions_root = transactions_root(&raws)?;

        let mut receipt_envelopes = Vec::with_capacity(included.len());
        let mut cumulative_through = Vec::with_capacity(included.len());
        let mut cumulative_gas_used = 0u64;
        for inc in &included {
            cumulative_gas_used = cumulative_gas_used
                .checked_add(inc.execution.gas_used)
                .ok_or_else(|| NodeError::Inconsistent("cumulative gas overflow".into()))?;
            cumulative_through.push(cumulative_gas_used);
            receipt_envelopes.push(receipt_envelope(
                inc.execution.status,
                cumulative_gas_used,
                inc.execution.logs.clone(),
            ));
        }
        let receipts_root = calculate_receipt_root(&receipt_envelopes);
        let state_root = state_root_after(&self.storage, &diff)?;

        let header = Header {
            parent_hash: parent.header.hash_slow(),
            number,
            timestamp: ctx.timestamp,
            gas_used: cumulative_gas_used,
            gas_limit: BLOCK_GAS_LIMIT,
            beneficiary: COINBASE,
            base_fee_per_gas: Some(ctx.basefee),
            state_root,
            transactions_root,
            receipts_root,
            ..Default::default()
        };
        let block_hash = header.hash_slow();
        let tx_hashes: Vec<B256> = included.iter().map(|inc| inc.execution.tx_hash).collect();

        let mut stored_txs = Vec::with_capacity(included.len());
        let mut stored_receipts = Vec::with_capacity(included.len());
        for (index, inc) in included.into_iter().enumerate() {
            let exec = inc.execution;
            stored_txs.push(StoredTx {
                hash: exec.tx_hash,
                raw: inc.raw,
                sender: exec.sender,
                block_number: number,
                block_hash,
                tx_index: index as u64,
            });
            stored_receipts.push(StoredReceipt {
                tx_hash: exec.tx_hash,
                tx_index: index as u64,
                block_number: number,
                block_hash,
                from: exec.sender,
                to: exec.to,
                contract_address: exec.contract_address,
                status: exec.status,
                gas_used: exec.gas_used,
                cumulative_gas_used: cumulative_through[index],
                logs: exec.logs,
            });
        }

        let block = StoredBlock {
            header,
            tx_hashes: tx_hashes.clone(),
        };

        self.storage
            .commit_block(&diff, &block, &stored_txs, &stored_receipts)?;

        Ok(SealedBlock {
            number,
            hash: block_hash,
            tx_hashes,
        })
    }

    pub fn latest_context(&self) -> Result<BlockContext, NodeError> {
        let tip = self.tip()?;
        Ok(BlockContext {
            number: tip.header.number,
            timestamp: tip.header.timestamp,
            beneficiary: COINBASE,
            gas_limit: BLOCK_GAS_LIMIT,
            basefee: tip.header.base_fee_per_gas.unwrap_or(INITIAL_BASE_FEE),
        })
    }

    fn tip(&self) -> Result<StoredBlock, NodeError> {
        let number = self
            .storage
            .latest_block_number()?
            .ok_or_else(|| NodeError::Inconsistent("no genesis block".into()))?;
        self.storage.get_block_by_number(number)?.ok_or_else(|| {
            NodeError::Inconsistent(format!("latest pointer references missing block {number}"))
        })
    }
}

#[derive(Debug, Clone)]
pub struct SealedBlock {
    pub number: u64,
    pub hash: B256,
    pub tx_hashes: Vec<B256>,
}

fn transactions_root(raws: &[Bytes]) -> Result<B256, NodeError> {
    let mut envelopes = Vec::with_capacity(raws.len());
    for raw in raws {
        envelopes.push(TxEnvelope::decode_2718(&mut raw.as_ref()).map_err(|e| {
            NodeError::Inconsistent(format!("just-executed tx failed to re-decode: {e}"))
        })?);
    }
    Ok(calculate_transaction_root(&envelopes))
}

fn receipt_envelope(status: bool, cumulative_gas_used: u64, logs: Vec<Log>) -> ReceiptEnvelope {
    let receipt = Receipt {
        status: Eip658Value::Eip658(status),
        cumulative_gas_used,
        logs,
    };
    ReceiptEnvelope::Legacy(receipt.with_bloom())
}

fn state_root_after(storage: &Storage, diff: &StateDiff) -> Result<B256, NodeError> {
    let mut accounts: BTreeMap<Address, AccountRecord> =
        storage.iter_accounts()?.into_iter().collect();
    for address in &diff.account_deletes {
        accounts.remove(address);
    }
    for (address, record) in &diff.account_upserts {
        accounts.insert(*address, record.clone());
    }

    let mut entries = Vec::with_capacity(accounts.len());
    for (address, record) in accounts {
        let storage_root = storage_root_after(storage, &address, diff)?;
        entries.push((
            address,
            TrieAccount {
                nonce: record.nonce,
                balance: record.balance,
                storage_root,
                code_hash: record.code_hash,
            },
        ));
    }

    Ok(state_root_unhashed(entries))
}

fn storage_root_after(
    storage: &Storage,
    address: &Address,
    diff: &StateDiff,
) -> Result<B256, NodeError> {
    let wiped = diff.storage_wipes.contains(address);
    let mut slots: BTreeMap<U256, U256> = if wiped {
        BTreeMap::new()
    } else {
        storage.iter_account_slots(address)?.into_iter().collect()
    };

    if !wiped {
        for (slot_address, slot) in &diff.slot_deletes {
            if slot_address == address {
                slots.remove(slot);
            }
        }
    }
    for (slot_address, slot, value) in &diff.slot_upserts {
        if slot_address == address {
            slots.insert(*slot, *value);
        }
    }

    if slots.is_empty() {
        return Ok(EMPTY_ROOT_HASH);
    }

    let hashed = slots
        .into_iter()
        .map(|(slot, value)| (B256::from(slot.to_be_bytes::<32>()), value));
    Ok(storage_root_unhashed(hashed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_consensus::{SignableTransaction, TxLegacy};
    use alloy_eips::eip2718::Encodable2718;
    use alloy_primitives::TxKind;
    use alloy_signer::SignerSync;
    use alloy_signer_local::PrivateKeySigner;

    const DEV_KEY_0: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

    const COUNTER_DEPLOY_CODE: &str =
        "6012600c60003960126000f36000546001018060005560005260206000f3";

    fn sign_raw_tx(signer: &PrivateKeySigner, nonce: u64, to: TxKind, input: Bytes) -> Bytes {
        let tx = TxLegacy {
            chain_id: Some(CHAIN_ID),
            nonce,
            gas_price: 1_000_000_000,
            gas_limit: 1_000_000,
            to,
            value: U256::ZERO,
            input,
        };
        let signature = signer.sign_hash_sync(&tx.signature_hash()).unwrap();
        Bytes::from(tx.into_signed(signature).encoded_2718())
    }

    fn new_chain() -> (tempfile::TempDir, Chain) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(Storage::open(dir.path()).unwrap());
        let chain = Chain::open(storage).unwrap();
        (dir, chain)
    }

    #[test]
    fn genesis_funds_dev_accounts_and_seals_block_zero() {
        let (_dir, chain) = new_chain();

        assert_eq!(chain.storage().latest_block_number().unwrap(), Some(0));
        for addr in DEV_ACCOUNTS {
            let acct = chain.storage().get_account(&addr).unwrap().unwrap();
            assert_eq!(acct.balance, genesis_balance());
            assert_eq!(acct.nonce, 0);
        }
    }

    #[test]
    fn deploy_then_increment_updates_receipt_and_state() {
        let (_dir, chain) = new_chain();
        let signer: PrivateKeySigner = DEV_KEY_0.parse().unwrap();
        let sender = signer.address();

        let deploy_code = Bytes::from(hex_bytes(COUNTER_DEPLOY_CODE));
        let deploy_hash = chain
            .mine_transaction(sign_raw_tx(&signer, 0, TxKind::Create, deploy_code))
            .unwrap();

        let deploy_receipt = chain.storage().get_receipt(&deploy_hash).unwrap().unwrap();
        assert!(deploy_receipt.status, "deployment should succeed");
        assert_eq!(deploy_receipt.block_number, 1);
        let contract = deploy_receipt
            .contract_address
            .expect("deployment yields a contract address");

        let deployed = chain.storage().get_account(&contract).unwrap().unwrap();
        let code = chain
            .storage()
            .get_code(&deployed.code_hash)
            .unwrap()
            .unwrap();
        assert_eq!(code.len(), 18);

        assert!(
            chain
                .storage()
                .get_slot(&contract, &U256::ZERO)
                .unwrap()
                .is_none()
        );

        let call_hash = chain
            .mine_transaction(sign_raw_tx(
                &signer,
                1,
                TxKind::Call(contract),
                Bytes::new(),
            ))
            .unwrap();

        let call_receipt = chain.storage().get_receipt(&call_hash).unwrap().unwrap();
        assert!(call_receipt.status, "increment call should succeed");
        assert_eq!(call_receipt.block_number, 2);
        assert_eq!(call_receipt.to, Some(contract));

        assert_eq!(
            chain.storage().get_slot(&contract, &U256::ZERO).unwrap(),
            Some(U256::from(1))
        );

        let sender_acct = chain.storage().get_account(&sender).unwrap().unwrap();
        assert_eq!(sender_acct.nonce, 2);
        assert!(
            sender_acct.balance < genesis_balance(),
            "gas should be charged"
        );

        chain
            .mine_transaction(sign_raw_tx(
                &signer,
                2,
                TxKind::Call(contract),
                Bytes::new(),
            ))
            .unwrap();
        assert_eq!(
            chain.storage().get_slot(&contract, &U256::ZERO).unwrap(),
            Some(U256::from(2))
        );
    }

    fn hex_bytes(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
}
