//! OS-level sandboxing and process-tree isolation (`M02` process tree, `M06` full sandbox).

#![deny(unsafe_code)]

pub mod process_tree;

pub use process_tree::{spawn_in_process_tree, ManagedChild};
