//! EVM execution layer: a [`revm::Database`] adapter over storage and the
//! transaction executor that drives revm and persists results.

pub mod db;
pub mod executor;
pub mod overlay;
