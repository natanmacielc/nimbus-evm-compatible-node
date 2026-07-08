use std::collections::{HashMap, HashSet};

use revm::Database;
use revm::primitives::{Address, B256, KECCAK_EMPTY, U256};
use revm::state::{AccountInfo, Bytecode, EvmState};

use crate::error::StorageError;
use crate::evm::db::{read_basic, read_block_hash, read_code, read_slot};
use crate::storage::Storage;
use crate::storage::types::{AccountRecord, StateDiff};

#[derive(Debug, Default)]
pub struct BlockOverlay {
    accounts: HashMap<Address, Option<AccountRecord>>,
    code: HashMap<B256, revm::primitives::Bytes>,
    slots: HashMap<Address, HashMap<U256, U256>>,
    wiped: HashSet<Address>,
}

impl BlockOverlay {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn merge(&mut self, state: EvmState) {
        for (address, account) in state {
            if !account.is_touched() {
                continue;
            }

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
                entry.insert(*slot, value.present_value);
            }
        }
    }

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

    fn account(&self, address: &Address) -> Option<&Option<AccountRecord>> {
        self.accounts.get(address)
    }

    fn slot(&self, address: &Address, slot: &U256) -> Option<U256> {
        self.slots.get(address).and_then(|s| s.get(slot)).copied()
    }

    fn is_wiped(&self, address: &Address) -> bool {
        self.wiped.contains(address)
    }
}

pub struct OverlayDb<'a> {
    storage: &'a Storage,
    overlay: &'a BlockOverlay,
}

impl<'a> OverlayDb<'a> {
    pub fn new(storage: &'a Storage, overlay: &'a BlockOverlay) -> Self {
        Self { storage, overlay }
    }
}

impl Database for OverlayDb<'_> {
    type Error = StorageError;

    fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>, Self::Error> {
        match self.overlay.account(&address) {
            Some(None) => Ok(None),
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
        if self.overlay.is_wiped(&address) {
            return Ok(U256::ZERO);
        }
        read_slot(self.storage, address, index)
    }

    fn block_hash(&mut self, number: u64) -> Result<B256, Self::Error> {
        read_block_hash(self.storage, number)
    }
}
