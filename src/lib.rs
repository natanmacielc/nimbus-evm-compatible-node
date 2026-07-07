//! nimbus — a minimal EVM-compatible node.
//!
//! Built as a technical assessment: JSON-RPC server (Phase 3) over an
//! EVM execution core (Phase 2) over a sled-backed persistence layer
//! (Phase 1, this milestone). Node distribution and parallel execution are
//! explicitly out of scope; see README.

pub mod chain;
pub mod error;
pub mod evm;
pub mod rpc;
pub mod storage;
