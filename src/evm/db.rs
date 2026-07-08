//! A [`revm::Database`] view over the node's [`Storage`].
//!
//! revm reads state through the `Database` trait during execution; this adapter
//! answers those reads from our sled-backed storage. It is intentionally a thin,
//! borrowing wrapper (`&Storage`) rather than an owning cache: each transaction
//! is executed against fresh storage state, and the results are written back
//! before the next transaction runs, so there is nothing to cache between calls.
//!
//! The adapter is read-only. revm accumulates writes in its own journal and
//! hands them back as an [`revm::state::EvmState`] after execution; persisting
//! that diff is the executor's job (see [`crate::evm::executor`]), not this
//! trait's — which is why we do not implement `DatabaseCommit`.

use revm::Database;
use revm::database_interface::DBErrorMarker;
use revm::primitives::{Address, B256, KECCAK_EMPTY, U256};
use revm::state::{AccountInfo, Bytecode};

use crate::error::StorageError;
use crate::storage::Storage;

/// Lets revm surface a [`StorageError`] as its database error type.
///
/// `DBErrorMarker` is revm's bound on `Database::Error`; implementing it here
/// means a disk failure during execution propagates as a real error instead of
/// being swallowed or panicking mid-transaction.
impl DBErrorMarker for StorageError {}

/// Borrowing adapter presenting [`Storage`] to revm as a `Database`.
pub struct StateDb<'a> {
    storage: &'a Storage,
}

impl<'a> StateDb<'a> {
    /// Wrap a storage handle for the duration of one execution.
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

// The following are the raw storage-backed reads behind [`Database`]. They are
// shared by [`StateDb`] and by the multi-transaction [`crate::evm::overlay`],
// which layers an in-memory overlay on top of these same reads.

/// Load an account's balance, nonce, and code from storage.
///
/// Returns `None` for addresses the node has never seen, which revm treats as
/// non-existent accounts. Bytecode is loaded eagerly (rather than deferring to
/// [`Database::code_by_hash`]) so revm always has the code in hand for
/// `CALL`/`EXTCODE*` without a second lookup.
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

/// Load contract bytecode by its keccak hash.
///
/// Missing code maps to empty bytecode rather than an error: an account may
/// legitimately reference `KECCAK_EMPTY`, and revm expects a `Bytecode` back,
/// never a lookup failure, for a hash it derived from valid state.
pub(crate) fn read_code(storage: &Storage, code_hash: B256) -> Result<Bytecode, StorageError> {
    match storage.get_code(&code_hash)? {
        Some(bytes) => Ok(Bytecode::new_raw(bytes)),
        None => Ok(Bytecode::default()),
    }
}

/// Read a contract storage slot from storage, defaulting to zero.
///
/// Ethereum storage is implicitly zero-initialized, so an absent slot is
/// `U256::ZERO`, not an error.
pub(crate) fn read_slot(
    storage: &Storage,
    address: Address,
    index: U256,
) -> Result<U256, StorageError> {
    Ok(storage.get_slot(&address, &index)?.unwrap_or(U256::ZERO))
}

/// Resolve a historical block hash (used by the `BLOCKHASH` opcode).
///
/// Unknown heights return the zero hash, matching how the EVM treats
/// out-of-range `BLOCKHASH` queries.
pub(crate) fn read_block_hash(storage: &Storage, number: u64) -> Result<B256, StorageError> {
    Ok(storage
        .get_block_by_number(number)?
        .map(|block| block.header.hash_slow())
        .unwrap_or(B256::ZERO))
}
