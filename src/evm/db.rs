use revm::Database;
use revm::database_interface::DBErrorMarker;
use revm::primitives::{Address, B256, KECCAK_EMPTY, U256};
use revm::state::{AccountInfo, Bytecode};

use crate::error::StorageError;
use crate::storage::Storage;

impl DBErrorMarker for StorageError {}

pub struct StateDb<'a> {
    storage: &'a Storage,
}

impl<'a> StateDb<'a> {
    pub fn new(storage: &'a Storage) -> Self {
        Self { storage }
    }
}

impl Database for StateDb<'_> {
    type Error = StorageError;

    fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>, Self::Error> {
        read_basic(self.storage, address)
    }

    fn code_by_hash(&mut self, code_hash: B256) -> Result<Bytecode, Self::Error> {
        read_code(self.storage, code_hash)
    }

    fn storage(&mut self, address: Address, index: U256) -> Result<U256, Self::Error> {
        read_slot(self.storage, address, index)
    }

    fn block_hash(&mut self, number: u64) -> Result<B256, Self::Error> {
        read_block_hash(self.storage, number)
    }
}

pub(crate) fn read_basic(
    storage: &Storage,
    address: Address,
) -> Result<Option<AccountInfo>, StorageError> {
    match storage.get_account(&address)? {
        Some(record) => {
            let code = if record.code_hash != KECCAK_EMPTY {
                storage.get_code(&record.code_hash)?.map(Bytecode::new_raw)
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
        None => Ok(None),
    }
}

pub(crate) fn read_code(storage: &Storage, code_hash: B256) -> Result<Bytecode, StorageError> {
    match storage.get_code(&code_hash)? {
        Some(bytes) => Ok(Bytecode::new_raw(bytes)),
        None => Ok(Bytecode::default()),
    }
}

pub(crate) fn read_slot(
    storage: &Storage,
    address: Address,
    index: U256,
) -> Result<U256, StorageError> {
    Ok(storage.get_slot(&address, &index)?.unwrap_or(U256::ZERO))
}

pub(crate) fn read_block_hash(storage: &Storage, number: u64) -> Result<B256, StorageError> {
    Ok(storage
        .get_block_by_number(number)?
        .map(|block| block.header.hash_slow())
        .unwrap_or(B256::ZERO))
}
