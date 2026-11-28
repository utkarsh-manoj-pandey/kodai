#![no_main]

use kodai_safety::{resolve, Access, Workspace};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        if let Ok(dir) = std::env::current_dir() {
            if let Ok(ws) = Workspace::new(dir) {
                let _ = resolve(&ws, s, Access::Read);
            }
        }
    }
});
