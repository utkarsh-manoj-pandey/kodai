#![no_main]

use std::sync::OnceLock;

use kodai_safety::{resolve, Access, Workspace};
use libfuzzer_sys::fuzz_target;

static WS: OnceLock<Option<Workspace>> = OnceLock::new();

fn fuzz_workspace() -> Option<&'static Workspace> {
    WS.get_or_init(|| {
        let root = std::env::temp_dir().join(format!("kodai-paths-fuzz-{}", std::process::id()));
        std::fs::create_dir_all(&root).ok()?;
        Workspace::new(root).ok()
    })
    .as_ref()
}

fuzz_target!(|data: &[u8]| {
    let Some(ws) = fuzz_workspace() else {
        return;
    };
    if let Ok(s) = std::str::from_utf8(data) {
        for access in [
            Access::Read,
            Access::Write,
            Access::Create,
            Access::Delete,
            Access::Exec,
        ] {
            if let Ok(safe) = resolve(ws, s, access) {
                let p = safe.as_path();
                assert!(
                    ws.allowed_roots.iter().any(|root| p.starts_with(root)),
                    "resolve escaped allowed_roots for access={access:?} input={s:?}: {}",
                    p.display()
                );
                let text = p.to_string_lossy();
                assert!(!text.contains('\0'));
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    let lower = name.to_ascii_lowercase();
                    assert_ne!(lower, ".env");
                    assert!(!lower.starts_with(".env."));
                }
            }
        }
    }
});
