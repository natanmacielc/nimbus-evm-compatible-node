//! Disk persistence layer backed by [`sled`].
//!
//! One [`Storage`] owns a single sled database with a named tree per record
//! kind. All chain state — accounts, code, storage slots, blocks,
//! transactions, receipts — flows through here, so "state survives restarts"
//! is a property of this module alone: everything above it is stateless with
//! respect to the disk.
//!
//! Encoding choices:
//! - **Keys** are fixed-width big-endian bytes (raw address/hash bytes, u64
//!   block numbers as 8 BE bytes, address‖slot concatenation) so lexicographic
//!   tree order matches numeric order and prefix scans per account work.
//! - **Values** holding structured records are JSON via serde — debuggable
//!   with standard tools, and performance is not a goal of this assessment.
//!   Raw byte values (bytecode, slot values) are stored as raw bytes.

pub mod types;

use std::path::Path;

use alloy_primitives::{Address, B256, Bytes, U256};
use serde::{Serialize, de::DeserializeOwned};

use crate::error::StorageError;
use types::{AccountRecord, StateDiff, StoredBlock, StoredReceipt, StoredTx};

/// Account state: address (20 bytes) → JSON [`AccountRecord`].
const TREE_ACCOUNTS: &str = "accounts";
/// Contract bytecode: code hash (32 bytes) → raw bytecode.
const TREE_CODE: &str = "code";
/// Contract storage: address ‖ slot (52 bytes) → raw 32-byte value.
const TREE_SLOTS: &str = "slots";
/// Blocks: block number (8 BE bytes) → JSON [`StoredBlock`].
const TREE_BLOCKS: &str = "blocks_by_number";
/// Block hash index: block hash (32 bytes) → block number (8 BE bytes).
const TREE_BLOCK_HASH_INDEX: &str = "block_hash_to_number";
/// Transactions: tx hash (32 bytes) → JSON [`StoredTx`].
const TREE_TXS: &str = "txs";
/// Receipts: tx hash (32 bytes) → JSON [`StoredReceipt`].
const TREE_RECEIPTS: &str = "receipts";
/// Node metadata (latest block number, etc.): string key → raw bytes.
const TREE_META: &str = "meta";

/// Key in [`TREE_META`] holding the latest block number (8 BE bytes).
const META_LATEST_BLOCK: &[u8] = b"latest_block";

/// Handle to the node's on-disk state.
///
/// Cheap to clone conceptually (sled trees are `Arc`s internally), but we keep
/// a single instance and share it behind the chain's synchronization instead —
/// the write path must be serialized anyway (see design decisions), so the
/// storage layer stays free of its own locking.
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
    /// Open (or create) the database at `path`.
    ///
    /// All trees are opened eagerly so that any disk-level problem surfaces
    /// at startup rather than mid-request.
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

    /// Force all buffered writes to disk.
    ///
    /// sled buffers asynchronously; the chain calls this at commit points
    /// (after mining a block) so that a crash or restart immediately after a
    /// commit cannot lose the block — the restart-persistence guarantee.
    pub fn flush(&self) -> Result<(), StorageError> {
        self.db.flush()?;
        Ok(())
    }

    // ---------------------------------------------------------------- accounts

    /// Fetch an account's state; `Ok(None)` if the address has never been
    /// written (which the EVM layer treats as a non-existent account).
    pub fn get_account(&self, address: &Address) -> Result<Option<AccountRecord>, StorageError> {
        get_json(&self.accounts, address.as_slice())
    }

    /// Create or overwrite an account's state.
    pub fn put_account(
        &self,
        address: &Address,
        account: &AccountRecord,
    ) -> Result<(), StorageError> {
        put_json(&self.accounts, address.as_slice(), account)
    }

    /// Remove an account record (selfdestruct / state-clearing).
    pub fn delete_account(&self, address: &Address) -> Result<(), StorageError> {
        self.accounts.remove(address.as_slice())?;
        Ok(())
    }

    // -------------------------------------------------------------------- code

    /// Fetch contract bytecode by its keccak hash.
    pub fn get_code(&self, code_hash: &B256) -> Result<Option<Bytes>, StorageError> {
        Ok(self
            .code
            .get(code_hash.as_slice())?
            .map(|ivec| Bytes::copy_from_slice(&ivec)))
    }

    /// Store contract bytecode under its keccak hash. Content-addressed, so
    /// overwriting an existing entry is a harmless no-op.
    pub fn put_code(&self, code_hash: &B256, code: &Bytes) -> Result<(), StorageError> {
        self.code.insert(code_hash.as_slice(), code.as_ref())?;
        Ok(())
    }

    // ------------------------------------------------------------------- slots

    /// Read a contract storage slot; `Ok(None)` if never written, which the
    /// EVM must interpret as zero (Ethereum storage is implicitly zeroed).
    pub fn get_slot(&self, address: &Address, slot: &U256) -> Result<Option<U256>, StorageError> {
        Ok(self
            .slots
            .get(slot_key(address, slot))?
            .map(|ivec| U256::from_be_slice(&ivec)))
    }

    /// Write a contract storage slot value.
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

    /// Delete a single storage slot (written back to zero).
    pub fn delete_slot(&self, address: &Address, slot: &U256) -> Result<(), StorageError> {
        self.slots.remove(slot_key(address, slot))?;
        Ok(())
    }

    /// Delete *all* storage slots belonging to `address`.
    ///
    /// Needed for selfdestruct semantics: the address prefix of the composite
    /// key makes this a bounded prefix scan rather than a full-tree sweep.
    pub fn delete_account_storage(&self, address: &Address) -> Result<(), StorageError> {
        for entry in self.slots.scan_prefix(address.as_slice()) {
            let (key, _) = entry?;
            self.slots.remove(key)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------ blocks

    /// Persist a block, index it by hash, and advance the latest-block pointer
    /// if this block extends the chain.
    ///
    /// Grouped into one call so a block can never be findable by number but
    /// not by hash (or vice versa) — the invariants live here, not in callers.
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

    /// Fetch a block by height; `Ok(None)` if the chain hasn't reached it.
    pub fn get_block_by_number(&self, number: u64) -> Result<Option<StoredBlock>, StorageError> {
        get_json(&self.blocks, &number.to_be_bytes())
    }

    /// Fetch a block by hash via the hash → number index.
    pub fn get_block_by_hash(&self, hash: &B256) -> Result<Option<StoredBlock>, StorageError> {
        match self.block_hash_index.get(hash.as_slice())? {
            Some(ivec) => self.get_block_by_number(be_bytes_to_u64(&ivec)),
            None => Ok(None),
        }
    }

    /// Height of the chain tip; `Ok(None)` before genesis is written.
    ///
    /// Kept as explicit metadata (rather than scanning the blocks tree) so
    /// "what is `latest`?" is a single point read on every RPC query.
    pub fn latest_block_number(&self) -> Result<Option<u64>, StorageError> {
        Ok(self
            .meta
            .get(META_LATEST_BLOCK)?
            .map(|ivec| be_bytes_to_u64(&ivec)))
    }

    // ------------------------------------------------------- txs and receipts

    /// Fetch a transaction by hash.
    pub fn get_tx(&self, hash: &B256) -> Result<Option<StoredTx>, StorageError> {
        get_json(&self.txs, hash.as_slice())
    }

    /// Persist a transaction under its hash.
    pub fn put_tx(&self, tx: &StoredTx) -> Result<(), StorageError> {
        put_json(&self.txs, tx.hash.as_slice(), tx)
    }

    /// Fetch a receipt by its transaction hash.
    pub fn get_receipt(&self, tx_hash: &B256) -> Result<Option<StoredReceipt>, StorageError> {
        get_json(&self.receipts, tx_hash.as_slice())
    }

    /// Persist a receipt under its transaction hash.
    pub fn put_receipt(&self, receipt: &StoredReceipt) -> Result<(), StorageError> {
        put_json(&self.receipts, receipt.tx_hash.as_slice(), receipt)
    }

    // ------------------------------------------------------- full-state scans

    /// Enumerate every stored account as `(address, record)`.
    ///
    /// Used to recompute the state root, which must fold in the entire account
    /// set (not just the accounts a single transaction touched). O(accounts);
    /// acceptable for a single-node dev chain.
    pub fn iter_accounts(&self) -> Result<Vec<(Address, AccountRecord)>, StorageError> {
        let mut out = Vec::new();
        for entry in self.accounts.iter() {
            let (key, value) = entry?;
            out.push((Address::from_slice(&key), serde_json::from_slice(&value)?));
        }
        Ok(out)
    }

    /// Enumerate one account's storage as `(slot, value)` pairs.
    ///
    /// Bounded by the address prefix of the composite slot key, so it scans only
    /// this contract's slots. Used to build the account's storage trie root.
    pub fn iter_account_slots(&self, address: &Address) -> Result<Vec<(U256, U256)>, StorageError> {
        let mut out = Vec::new();
        for entry in self.slots.scan_prefix(address.as_slice()) {
            let (key, value) = entry?;
            // Composite key is 20-byte address ‖ 32-byte slot; take the slot half.
            out.push((U256::from_be_slice(&key[20..]), U256::from_be_slice(&value)));
        }
        Ok(out)
    }

    // ------------------------------------------------------------ atomic commit

    /// Atomically commit one mined block: its state diff, the block, all of the
    /// block's transactions and receipts, and the advanced chain-tip pointer — all
    /// inside a single sled transaction, then flush to disk. `txs` and `receipts`
    /// carry one entry per included transaction (empty for an empty block).
    ///
    /// Either every write lands or none do. This is what upgrades the durability
    /// guarantee from "each write flushed in turn" to "a crash mid-mine can never
    /// leave state applied without the block that produced it" (or vice versa).
    /// The write path is still expected to be serialized by a single writer; this
    /// method provides atomicity, not concurrency control.
    pub fn commit_block(
        &self,
        diff: &StateDiff,
        block: &StoredBlock,
        txs: &[StoredTx],
        receipts: &[StoredReceipt],
    ) -> Result<(), StorageError> {
        use sled::Transactional;
        use sled::transaction::TransactionError;

        // sled transactions cannot iterate, so resolve any selfdestruct storage
        // wipes to concrete keys up front. Safe because the write path is
        // single-threaded, so nothing mutates these slots between here and commit.
        let mut wipe_keys: Vec<sled::IVec> = Vec::new();
        for address in &diff.storage_wipes {
            for entry in self.slots.scan_prefix(address.as_slice()) {
                let (key, _) = entry?;
                wipe_keys.push(key);
            }
        }

        // Serialize every JSON value *before* entering the transaction: the
        // closure must be infallible (sled may retry it on conflict), whereas
        // serialization can fail. Byte-level writes inside the closure cannot.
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
                    // 1. State diff — deletes first, then upserts.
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

                    // 2. Block, its hash index, and every transaction + receipt.
                    blocks.insert(&block_number_be[..], block_json.clone())?;
                    block_hash_index.insert(block_hash.as_slice(), &block_number_be[..])?;
                    for (hash, bytes) in &tx_bytes {
                        txs.insert(hash.as_slice(), bytes.clone())?;
                    }
                    for (hash, bytes) in &receipt_bytes {
                        receipts.insert(hash.as_slice(), bytes.clone())?;
                    }

                    // 3. Advance the tip: a mined block always extends the chain.
                    meta.insert(META_LATEST_BLOCK, &block_number_be[..])?;

                    Ok(())
                },
            )
            .map_err(|err: TransactionError<()>| match err {
                TransactionError::Storage(err) => StorageError::Sled(err),
                // The closure never calls `abort`, so this arm is unreachable.
                TransactionError::Abort(()) => {
                    unreachable!("commit_block never aborts its transaction")
                }
            })?;

        self.db.flush()?;
        Ok(())
    }
}

/// Composite key for a storage slot: 20-byte address ‖ 32-byte slot index.
///
/// The address comes first so all slots of one contract are contiguous,
/// enabling the prefix scan in [`Storage::delete_account_storage`].
fn slot_key(address: &Address, slot: &U256) -> [u8; 52] {
    let mut key = [0u8; 52];
    key[..20].copy_from_slice(address.as_slice());
    key[20..].copy_from_slice(&slot.to_be_bytes::<32>());
    key
}

/// Decode a big-endian u64 key/value, tolerating short slices defensively.
fn be_bytes_to_u64(bytes: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let len = bytes.len().min(8);
    buf[8 - len..].copy_from_slice(&bytes[bytes.len() - len..]);
    u64::from_be_bytes(buf)
}

/// Read and JSON-decode a value; `Ok(None)` when the key is absent.
fn get_json<T: DeserializeOwned>(tree: &sled::Tree, key: &[u8]) -> Result<Option<T>, StorageError> {
    match tree.get(key)? {
        Some(ivec) => Ok(Some(serde_json::from_slice(&ivec)?)),
        None => Ok(None),
    }
}

/// JSON-encode and write a value.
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

        // Prefix delete must clear only the targeted contract's slots.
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
        use types::StateDiff;

        let (_dir, storage) = temp_storage();
        let account = address!("f39fd6e51aad88f6f4ce6ab8827279cfffb92266");
        let contract = address!("5fbdb2315678afecb367f032d93f642f64180aa3");
        let code = Bytes::from_static(&[0x60, 0x00, 0x60, 0x00, 0xf3]);
        let code_hash = keccak256(&code);

        // A pre-existing slot that this block wipes (simulating selfdestruct).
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

        // Every write in the diff landed.
        assert_eq!(
            storage.get_account(&account).unwrap(),
            Some(sample_account())
        );
        assert_eq!(storage.get_code(&code_hash).unwrap(), Some(code));
        assert_eq!(
            storage.get_slot(&contract, &U256::ZERO).unwrap(),
            Some(U256::from(7))
        );
        // The wiped account and its storage are gone.
        assert!(storage.get_slot(&doomed, &U256::ZERO).unwrap().is_none());
        // Block, tx, receipt, and the advanced tip are all present.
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

        // Write everything, flush, and drop the handle — simulates a shutdown.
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

        // Reopen from the same path — everything must still be there.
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
