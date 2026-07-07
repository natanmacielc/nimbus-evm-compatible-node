//! Node binary entry point.
//!
//! Phase 1 ships only the persistence layer; the JSON-RPC server wiring
//! arrives in Phase 3, at which point this will open storage, initialize
//! genesis, and serve requests.

fn main() {
    println!("nimbus: JSON-RPC server arrives in Phase 3; run `cargo test` for now");
}
