//! In-memory state overlay for executing a multi-transaction block.
//!
//! A single-transaction block can execute directly against storage: nothing it
//! reads was changed earlier in the same block. A block that bundles several
//! transactions cannot — transaction *k+1* must observe the effects of
//! transactions *0..=k*, which are not yet on disk (the whole block commits
//! atomically at the end, see [`crate::storage::Storage::commit_block`]).
//!
//! [`BlockOverlay`] bridges that gap. It accumulates each executed transaction's
//! state changes in memory; [`OverlayDb`] presents "storage with the overlay
//! applied" to revm as a read-only [`Database`], so later transactions see
//! earlier ones. When the block is sealed, [`BlockOverlay::into_diff`] collapses
//! the accumulated changes into a single [`StateDiff`] for the atomic commit.
//!
//! This is also the seam the parallel-execution work builds on: the overlay is a
//! single-threaded, sequential version of the multi-version state a parallel
//! executor maintains.

use std::collections::{HashMap, HashSet};

use revm::Database;
use revm::primitives::{Address, B256, KECCAK_EMPTY, U256};
use revm::state::{AccountInfo, Bytecode, EvmState};

use crate::error::StorageError;
use crate::evm::db::{read_basic, read_block_hash, read_code, read_slot};
use crate::storage::Storage;
use crate::storage::types::{AccountRecord, StateDiff};

/// Accumulated, not-yet-committed state changes of an in-progress block.
///
/// `None` in `accounts` marks an account deleted this block; `Some` an upsert.
/// `wiped` records accounts whose *pre-block* storage must be cleared on commit
/// (selfdestruct), kept separate from `accounts` so a selfdestruct-then-recreate
/// within one block both wipes the old storage and writes the new account.
#[derive(Debug, Default)]
pub struct BlockOverlay {
    accounts: HashMap<Address, Option<AccountRecord>>,
    code: HashMap<B256, revm::primitives::Bytes>,
    slots: HashMap<Address, HashMap<U256, U256>>,
    wiped: HashSet<Address>,
}

impl BlockOverlay {
    /// A fresh overlay with no pending changes.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one executed transaction's revm state into the overlay.
    ///
    /// Mirrors the single-transaction diff logic, but into the overlay's maps so
    /// the *next* transaction in the block reads these values.
    pub fn merge(&mut self, state: EvmState) {
        for (address, account) in state {
            // Untouched accounts were only read, never modified.
            if !account.is_touched() {
                continue;
            }

            // Selfdestructed / emptied accounts are erased, storage and all.
            if account.is_selfdestructed() || account.is_empty() {
                self.accounts.insert(address, None);
                self.wiped.insert(address);
                self.slots.remove(&address);
                continue;
            }

            let info = &account.info;
            if info.code_hash != KECCAK_EMPTY
                && let Some(code) = &info.code
            {
                self.code.insert(info.code_hash, code.original_bytes());
            }

            self.accounts.insert(
                address,
                Some(AccountRecord {
                    balance: info.balance,
                    nonce: info.nonce,
                    code_hash: info.code_hash,
                }),
            );

            let entry = self.slots.entry(address).or_default();
            for (slot, value) in account.changed_storage_slots() {
                // Store the present value (zero means "cleared"); resolved at commit.
                entry.insert(*slot, value.present_value);
            }
        }
    }

    /// Collapse the accumulated changes into a single committable [`StateDiff`].
    pub fn into_diff(self) -> StateDiff {
        let mut diff = StateDiff::default();

        for (address, account) in self.accounts {
            match account {
                Some(record) => diff.account_upserts.push((address, record)),
                None => diff.account_deletes.push(address),
            }
        }
        for (code_hash, bytecode) in self.code {
            diff.code_upserts.push((code_hash, bytecode));
        }
        for address in self.wiped {
            diff.storage_wipes.push(address);
        }
        for (address, slots) in self.slots {
            for (slot, value) in slots {
                if value.is_zero() {
                    diff.slot_deletes.push((address, slot));
                } else {
                    diff.slot_upserts.push((address, slot, value));
                }
            }
        }

        diff
    }

    /// Overlay view of an account: `None` = not overlaid (defer to storage),
    /// `Some(None)` = deleted this block, `Some(Some(record))` = upserted.
    fn account(&self, address: &Address) -> Option<&Option<AccountRecord>> {
        self.accounts.get(address)
    }

    /// Overlay view of a storage slot, if this block touched it.
    fn slot(&self, address: &Address, slot: &U256) -> Option<U256> {
        self.slots.get(address).and_then(|s| s.get(slot)).copied()
    }

    /// Whether this block wiped the account's pre-block storage.
    fn is_wiped(&self, address: &Address) -> bool {
        self.wiped.contains(address)
    }
}

/// A read-only [`Database`] presenting `storage` with `overlay` applied on top.
///
/// Constructed fresh per transaction (cheap — it only borrows), so the executor
/// can run each transaction against the effects of the ones before it in the
/// block, then merge the result back into the overlay.
pub struct OverlayDb<'a> {
    storage: &'a Storage,
    overlay: &'a BlockOverlay,
}

impl<'a> OverlayDb<'a> {
    /// Wrap storage and the current block overlay for one transaction.
    pub fn new(storage: &'a Storage, overlay: &'a BlockOverlay) -> Self {
        Self { storage, overlay }
    }
}

impl Database for OverlayDb<'_> {
    type Error = StorageError;

    fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>, Self::Error> {
        match self.overlay.account(&address) {
            // Deleted earlier in this block.
            Some(None) => Ok(None),
            // Upserted earlier in this block; resolve its code from the overlay
            // first (freshly deployed this block), then storage.
            Some(Some(record)) => {
                let code = if record.code_hash != KECCAK_EMPTY {
                    match self.overlay.code.get(&record.code_hash) {
                        Some(bytes) => Some(Bytecode::new_raw(bytes.clone())),
                        None => self
                            .storage
                            .get_code(&record.code_hash)?
                            .map(Bytecode::new_raw),
                    }
                } else {
                    None
                };
                Ok(Some(AccountInfo {
                    balance: record.balance,
                    nonce: record.nonce,
                    code_hash: record.code_hash,
                    code,
                    ..Default::default()
                }))
            }
            // Untouched this block: fall through to storage.
            None => read_basic(self.storage, address),
        }
    }

    fn code_by_hash(&mut self, code_hash: B256) -> Result<Bytecode, Self::Error> {
        if let Some(bytes) = self.overlay.code.get(&code_hash) {
            return Ok(Bytecode::new_raw(bytes.clone()));
        }
        read_code(self.storage, code_hash)
    }

    fn storage(&mut self, address: Address, index: U256) -> Result<U256, Self::Error> {
        if let Some(value) = self.overlay.slot(&address, &index) {
            return Ok(value);
        }
        // A wiped account's pre-block slots read as zero.
        if self.overlay.is_wiped(&address) {
            return Ok(U256::ZERO);
        }
        read_slot(self.storage, address, index)
    }

    fn block_hash(&mut self, number: u64) -> Result<B256, Self::Error> {
        read_block_hash(self.storage, number)
    }
}
