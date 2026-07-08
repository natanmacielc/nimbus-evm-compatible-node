pub mod types;

use std::path::Path;

use alloy_primitives::{Address, B256, Bytes, U256};
use serde::{Serialize, de::DeserializeOwned};

use crate::error::StorageError;
use types::{AccountRecord, StateDiff, StoredBlock, StoredReceipt, StoredTx};

const TREE_ACCOUNTS: &str = "accounts";
const TREE_CODE: &str = "code";
const TREE_SLOTS: &str = "slots";
const TREE_BLOCKS: &str = "blocks_by_number";
const TREE_BLOCK_HASH_INDEX: &str = "block_hash_to_number";
const TREE_TXS: &str = "txs";
const TREE_RECEIPTS: &str = "receipts";
const TREE_META: &str = "meta";

const META_LATEST_BLOCK: &[u8] = b"latest_block";

pub struct Storage {
    db: sled::Db,
    accounts: sled::Tree,
    code: sled::Tree,
    slots: sled::Tree,
    blocks: sled::Tree,
    block_hash_index: sled::Tree,
    txs: sled::Tree,
    receipts: sled::Tree,
    meta: sled::Tree,
}

impl Storage {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let db = sled::open(path)?;
        Ok(Self {
            accounts: db.open_tree(TREE_ACCOUNTS)?,
            code: db.open_tree(TREE_CODE)?,
            slots: db.open_tree(TREE_SLOTS)?,
            blocks: db.open_tree(TREE_BLOCKS)?,
            block_hash_index: db.open_tree(TREE_BLOCK_HASH_INDEX)?,
            txs: db.open_tree(TREE_TXS)?,
            receipts: db.open_tree(TREE_RECEIPTS)?,
            meta: db.open_tree(TREE_META)?,
            db,
        })
    }

    pub fn flush(&self) -> Result<(), StorageError> {
        self.db.flush()?;
        Ok(())
    }

    pub fn get_account(&self, address: &Address) -> Result<Option<AccountRecord>, StorageError> {
        get_json(&self.accounts, address.as_slice())
    }

    pub fn put_account(
        &self,
        address: &Address,
        account: &AccountRecord,
    ) -> Result<(), StorageError> {
        put_json(&self.accounts, address.as_slice(), account)
    }

    pub fn delete_account(&self, address: &Address) -> Result<(), StorageError> {
        self.accounts.remove(address.as_slice())?;
        Ok(())
    }

    pub fn get_code(&self, code_hash: &B256) -> Result<Option<Bytes>, StorageError> {
        Ok(self
            .code
            .get(code_hash.as_slice())?
            .map(|ivec| Bytes::copy_from_slice(&ivec)))
    }

    pub fn put_code(&self, code_hash: &B256, code: &Bytes) -> Result<(), StorageError> {
        self.code.insert(code_hash.as_slice(), code.as_ref())?;
        Ok(())
    }

    pub fn get_slot(&self, address: &Address, slot: &U256) -> Result<Option<U256>, StorageError> {
        Ok(self
            .slots
            .get(slot_key(address, slot))?
            .map(|ivec| U256::from_be_slice(&ivec)))
    }

    pub fn put_slot(
        &self,
        address: &Address,
        slot: &U256,
        value: &U256,
    ) -> Result<(), StorageError> {
        self.slots
            .insert(slot_key(address, slot), &value.to_be_bytes::<32>())?;
        Ok(())
    }

    pub fn delete_slot(&self, address: &Address, slot: &U256) -> Result<(), StorageError> {
        self.slots.remove(slot_key(address, slot))?;
        Ok(())
    }

    pub fn delete_account_storage(&self, address: &Address) -> Result<(), StorageError> {
        for entry in self.slots.scan_prefix(address.as_slice()) {
            let (key, _) = entry?;
            self.slots.remove(key)?;
        }
        Ok(())
    }

    pub fn put_block(&self, block: &StoredBlock) -> Result<(), StorageError> {
        let number = block.header.number;
        let hash = block.header.hash_slow();
        put_json(&self.blocks, &number.to_be_bytes(), block)?;
        self.block_hash_index
            .insert(hash.as_slice(), &number.to_be_bytes())?;
        let advances = self
            .latest_block_number()?
            .is_none_or(|latest| number > latest);
        if advances {
            self.meta.insert(META_LATEST_BLOCK, &number.to_be_bytes())?;
        }
        Ok(())
    }

    pub fn get_block_by_number(&self, number: u64) -> Result<Option<StoredBlock>, StorageError> {
        get_json(&self.blocks, &number.to_be_bytes())
    }

    pub fn get_block_by_hash(&self, hash: &B256) -> Result<Option<StoredBlock>, StorageError> {
        match self.block_hash_index.get(hash.as_slice())? {
            Some(ivec) => self.get_block_by_number(be_bytes_to_u64(&ivec)),
            None => Ok(None),
        }
    }

    pub fn latest_block_number(&self) -> Result<Option<u64>, StorageError> {
        Ok(self
            .meta
            .get(META_LATEST_BLOCK)?
            .map(|ivec| be_bytes_to_u64(&ivec)))
    }

    pub fn get_tx(&self, hash: &B256) -> Result<Option<StoredTx>, StorageError> {
        get_json(&self.txs, hash.as_slice())
    }

    pub fn put_tx(&self, tx: &StoredTx) -> Result<(), StorageError> {
        put_json(&self.txs, tx.hash.as_slice(), tx)
    }

    pub fn get_receipt(&self, tx_hash: &B256) -> Result<Option<StoredReceipt>, StorageError> {
        get_json(&self.receipts, tx_hash.as_slice())
    }

    pub fn put_receipt(&self, receipt: &StoredReceipt) -> Result<(), StorageError> {
        put_json(&self.receipts, receipt.tx_hash.as_slice(), receipt)
    }

    pub fn iter_accounts(&self) -> Result<Vec<(Address, AccountRecord)>, StorageError> {
        let mut out = Vec::new();
        for entry in self.accounts.iter() {
            let (key, value) = entry?;
            out.push((Address::from_slice(&key), serde_json::from_slice(&value)?));
        }
        Ok(out)
    }

    pub fn iter_account_slots(&self, address: &Address) -> Result<Vec<(U256, U256)>, StorageError> {
        let mut out = Vec::new();
        for entry in self.slots.scan_prefix(address.as_slice()) {
            let (key, value) = entry?;
            out.push((U256::from_be_slice(&key[20..]), U256::from_be_slice(&value)));
        }
        Ok(out)
    }

    pub fn commit_block(
        &self,
        diff: &StateDiff,
        block: &StoredBlock,
        txs: &[StoredTx],
        receipts: &[StoredReceipt],
    ) -> Result<(), StorageError> {
        use sled::Transactional;
        use sled::transaction::TransactionError;

        let mut wipe_keys: Vec<sled::IVec> = Vec::new();
        for address in &diff.storage_wipes {
            for entry in self.slots.scan_prefix(address.as_slice()) {
                let (key, _) = entry?;
                wipe_keys.push(key);
            }
        }

        let account_bytes = diff
            .account_upserts
            .iter()
            .map(|(address, record)| Ok((*address, serde_json::to_vec(record)?)))
            .collect::<Result<Vec<_>, StorageError>>()?;
        let block_number_be = block.header.number.to_be_bytes();
        let block_hash = block.header.hash_slow();
        let block_json = serde_json::to_vec(block)?;
        let tx_bytes = txs
            .iter()
            .map(|tx| Ok((tx.hash, serde_json::to_vec(tx)?)))
            .collect::<Result<Vec<_>, StorageError>>()?;
        let receipt_bytes = receipts
            .iter()
            .map(|receipt| Ok((receipt.tx_hash, serde_json::to_vec(receipt)?)))
            .collect::<Result<Vec<_>, StorageError>>()?;

        let trees = (
            &self.accounts,
            &self.code,
            &self.slots,
            &self.blocks,
            &self.block_hash_index,
            &self.txs,
            &self.receipts,
            &self.meta,
        );

        trees
            .transaction(
                |(accounts, code, slots, blocks, block_hash_index, txs, receipts, meta)| {
                    for address in &diff.account_deletes {
                        accounts.remove(address.as_slice())?;
                    }
                    for key in &wipe_keys {
                        slots.remove(key.as_ref())?;
                    }
                    for (address, bytes) in &account_bytes {
                        accounts.insert(address.as_slice(), bytes.clone())?;
                    }
                    for (code_hash, bytecode) in &diff.code_upserts {
                        code.insert(code_hash.as_slice(), bytecode.as_ref())?;
                    }
                    for (address, slot, value) in &diff.slot_upserts {
                        slots
                            .insert(&slot_key(address, slot)[..], &value.to_be_bytes::<32>()[..])?;
                    }
                    for (address, slot) in &diff.slot_deletes {
                        slots.remove(&slot_key(address, slot)[..])?;
                    }
                    blocks.insert(&block_number_be[..], block_json.clone())?;
                    block_hash_index.insert(block_hash.as_slice(), &block_number_be[..])?;
                    for (hash, bytes) in &tx_bytes {
                        txs.insert(hash.as_slice(), bytes.clone())?;
                    }
                    for (hash, bytes) in &receipt_bytes {
                        receipts.insert(hash.as_slice(), bytes.clone())?;
                    }
                    meta.insert(META_LATEST_BLOCK, &block_number_be[..])?;
                    Ok(())
                },
            )
            .map_err(|err: TransactionError<()>| match err {
                TransactionError::Storage(err) => StorageError::Sled(err),
                TransactionError::Abort(()) => {
                    unreachable!("commit_block never aborts its transaction")
                }
            })?;

        self.db.flush()?;
        Ok(())
    }
}

fn slot_key(address: &Address, slot: &U256) -> [u8; 52] {
    let mut key = [0u8; 52];
    key[..20].copy_from_slice(address.as_slice());
    key[20..].copy_from_slice(&slot.to_be_bytes::<32>());
    key
}

fn be_bytes_to_u64(bytes: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let len = bytes.len().min(8);
    buf[8 - len..].copy_from_slice(&bytes[bytes.len() - len..]);
    u64::from_be_bytes(buf)
}

fn get_json<T: DeserializeOwned>(tree: &sled::Tree, key: &[u8]) -> Result<Option<T>, StorageError> {
    match tree.get(key)? {
        Some(ivec) => Ok(Some(serde_json::from_slice(&ivec)?)),
        None => Ok(None),
    }
}

fn put_json<T: Serialize>(tree: &sled::Tree, key: &[u8], value: &T) -> Result<(), StorageError> {
    tree.insert(key, serde_json::to_vec(value)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_consensus::Header;
    use alloy_primitives::{address, b256, keccak256};

    fn temp_storage() -> (tempfile::TempDir, Storage) {
        let dir = tempfile::tempdir().expect("create tempdir");
        let storage = Storage::open(dir.path()).expect("open storage");
        (dir, storage)
    }

    fn sample_account() -> AccountRecord {
        AccountRecord {
            balance: U256::from(1_000_000_000_000_000_000u128),
            nonce: 7,
            code_hash: b256!("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"),
        }
    }

    #[test]
    fn account_round_trip() {
        let (_dir, storage) = temp_storage();
        let addr = address!("f39fd6e51aad88f6f4ce6ab8827279cfffb92266");

        assert!(storage.get_account(&addr).unwrap().is_none());

        let account = sample_account();
        storage.put_account(&addr, &account).unwrap();
        assert_eq!(storage.get_account(&addr).unwrap(), Some(account));

        storage.delete_account(&addr).unwrap();
        assert!(storage.get_account(&addr).unwrap().is_none());
    }

    #[test]
    fn slot_round_trip_and_prefix_delete() {
        let (_dir, storage) = temp_storage();
        let contract = address!("5fbdb2315678afecb367f032d93f642f64180aa3");
        let neighbor = address!("5fbdb2315678afecb367f032d93f642f64180aa4");

        let slot0 = U256::ZERO;
        let slot1 = U256::from(1);
        assert!(storage.get_slot(&contract, &slot0).unwrap().is_none());

        storage
            .put_slot(&contract, &slot0, &U256::from(42))
            .unwrap();
        storage.put_slot(&contract, &slot1, &U256::MAX).unwrap();
        storage.put_slot(&neighbor, &slot0, &U256::from(7)).unwrap();

        assert_eq!(
            storage.get_slot(&contract, &slot0).unwrap(),
            Some(U256::from(42))
        );
        assert_eq!(
            storage.get_slot(&contract, &slot1).unwrap(),
            Some(U256::MAX)
        );

        storage.delete_account_storage(&contract).unwrap();
        assert!(storage.get_slot(&contract, &slot0).unwrap().is_none());
        assert!(storage.get_slot(&contract, &slot1).unwrap().is_none());
        assert_eq!(
            storage.get_slot(&neighbor, &slot0).unwrap(),
            Some(U256::from(7))
        );
    }

    #[test]
    fn code_round_trip() {
        let (_dir, storage) = temp_storage();
        let code = Bytes::from_static(&[0x60, 0x01, 0x60, 0x00, 0x55]);
        let hash = keccak256(&code);

        assert!(storage.get_code(&hash).unwrap().is_none());
        storage.put_code(&hash, &code).unwrap();
        assert_eq!(storage.get_code(&hash).unwrap(), Some(code));
    }

    #[test]
    fn block_by_number_hash_and_latest_pointer() {
        let (_dir, storage) = temp_storage();

        let genesis = StoredBlock {
            header: Header {
                number: 0,
                timestamp: 1_700_000_000,
                ..Default::default()
            },
            tx_hashes: vec![],
        };
        let block1 = StoredBlock {
            header: Header {
                number: 1,
                parent_hash: genesis.header.hash_slow(),
                timestamp: 1_700_000_001,
                ..Default::default()
            },
            tx_hashes: vec![b256!(
                "00000000000000000000000000000000000000000000000000000000000000aa"
            )],
        };

        assert!(storage.latest_block_number().unwrap().is_none());

        storage.put_block(&genesis).unwrap();
        storage.put_block(&block1).unwrap();

        assert_eq!(storage.latest_block_number().unwrap(), Some(1));
        assert_eq!(
            storage.get_block_by_number(0).unwrap(),
            Some(genesis.clone())
        );
        assert_eq!(
            storage
                .get_block_by_hash(&block1.header.hash_slow())
                .unwrap(),
            Some(block1)
        );
        assert!(storage.get_block_by_number(2).unwrap().is_none());
    }

    #[test]
    fn commit_block_applies_diff_block_tx_and_receipt_atomically() {
        let (_dir, storage) = temp_storage();
        let account = address!("f39fd6e51aad88f6f4ce6ab8827279cfffb92266");
        let contract = address!("5fbdb2315678afecb367f032d93f642f64180aa3");
        let code = Bytes::from_static(&[0x60, 0x00, 0x60, 0x00, 0xf3]);
        let code_hash = keccak256(&code);

        let doomed = address!("000000000000000000000000000000000000dead");
        storage
            .put_slot(&doomed, &U256::ZERO, &U256::from(99))
            .unwrap();

        let diff = StateDiff {
            account_upserts: vec![(account, sample_account())],
            account_deletes: vec![doomed],
            code_upserts: vec![(code_hash, code.clone())],
            slot_upserts: vec![(contract, U256::ZERO, U256::from(7))],
            slot_deletes: vec![],
            storage_wipes: vec![doomed],
        };

        let header = Header {
            number: 1,
            ..Default::default()
        };
        let block = StoredBlock {
            header,
            tx_hashes: vec![b256!(
                "00000000000000000000000000000000000000000000000000000000000000aa"
            )],
        };
        let block_hash = block.header.hash_slow();
        let tx = StoredTx {
            hash: b256!("00000000000000000000000000000000000000000000000000000000000000aa"),
            raw: Bytes::from_static(&[0x01, 0x02]),
            sender: account,
            block_number: 1,
            block_hash,
            tx_index: 0,
        };
        let receipt = StoredReceipt {
            tx_hash: tx.hash,
            tx_index: 0,
            block_number: 1,
            block_hash,
            from: account,
            to: None,
            contract_address: Some(contract),
            status: true,
            gas_used: 21_000,
            cumulative_gas_used: 21_000,
            logs: vec![],
        };

        storage
            .commit_block(
                &diff,
                &block,
                std::slice::from_ref(&tx),
                std::slice::from_ref(&receipt),
            )
            .unwrap();

        assert_eq!(
            storage.get_account(&account).unwrap(),
            Some(sample_account())
        );
        assert_eq!(storage.get_code(&code_hash).unwrap(), Some(code));
        assert_eq!(
            storage.get_slot(&contract, &U256::ZERO).unwrap(),
            Some(U256::from(7))
        );
        assert!(storage.get_slot(&doomed, &U256::ZERO).unwrap().is_none());
        assert_eq!(storage.latest_block_number().unwrap(), Some(1));
        assert_eq!(storage.get_block_by_number(1).unwrap(), Some(block));
        assert!(storage.get_block_by_hash(&block_hash).unwrap().is_some());
        assert_eq!(storage.get_tx(&tx.hash).unwrap(), Some(tx));
        assert_eq!(
            storage.get_receipt(&receipt.tx_hash).unwrap(),
            Some(receipt)
        );
    }

    #[test]
    fn data_survives_reopen() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let addr = address!("f39fd6e51aad88f6f4ce6ab8827279cfffb92266");
        let contract = address!("5fbdb2315678afecb367f032d93f642f64180aa3");
        let account = sample_account();
        let code = Bytes::from_static(&[0xfe, 0xed, 0xbe, 0xef]);
        let code_hash = keccak256(&code);
        let block = StoredBlock {
            header: Header {
                number: 0,
                ..Default::default()
            },
            tx_hashes: vec![],
        };

        {
            let storage = Storage::open(dir.path()).expect("open storage");
            storage.put_account(&addr, &account).unwrap();
            storage
                .put_slot(&contract, &U256::ZERO, &U256::from(1234))
                .unwrap();
            storage.put_code(&code_hash, &code).unwrap();
            storage.put_block(&block).unwrap();
            storage.flush().unwrap();
        }

        let storage = Storage::open(dir.path()).expect("reopen storage");
        assert_eq!(storage.get_account(&addr).unwrap(), Some(account));
        assert_eq!(
            storage.get_slot(&contract, &U256::ZERO).unwrap(),
            Some(U256::from(1234))
        );
        assert_eq!(storage.get_code(&code_hash).unwrap(), Some(code));
        assert_eq!(storage.latest_block_number().unwrap(), Some(0));
        assert_eq!(storage.get_block_by_number(0).unwrap(), Some(block));
    }
}
