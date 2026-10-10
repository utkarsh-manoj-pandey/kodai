use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::path::Path;

use crate::diff::{apply_surgical_edit, generate_unified_diff};
use crate::indexer::{index_workspace, render_tree, IndexOptions};
use crate::sandbox::run_sandboxed_command;
use crate::searcher::{find_files, search_code};
use crate::tokens::count_tokens;

fn to_c_string(s: String) -> *mut c_char {
    CString::new(s).unwrap_or_default().into_raw()
}

#[no_mangle]
pub extern "C" fn kodai_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            let _ = CString::from_raw(ptr);
        }
    }
}

#[no_mangle]
pub extern "C" fn kodai_index_workspace(
    root: *const c_char,
    max_depth: usize,
    max_files: usize,
) -> *mut c_char {
    if root.is_null() {
        return std::ptr::null_mut();
    }
    let c_str = unsafe { CStr::from_ptr(root) };
    let root_str = match c_str.to_str() {
        Ok(s) => s,
        Err(_) => return std::ptr::null_mut(),
    };

    let mut opts = IndexOptions::default();
    if max_depth > 0 {
        opts.max_depth = max_depth;
    }
    if max_files > 0 {
        opts.max_files = max_files;
    }

    let index = index_workspace(root_str, &opts);
    let json = serde_json::to_string(&index).unwrap_or_else(|_| "{}".to_string());
    to_c_string(json)
}

#[no_mangle]
pub extern "C" fn kodai_render_tree(root: *const c_char, max_depth: usize) -> *mut c_char {
    if root.is_null() {
        return std::ptr::null_mut();
    }
    let c_str = unsafe { CStr::from_ptr(root) };
    let root_str = match c_str.to_str() {
        Ok(s) => s,
        Err(_) => return std::ptr::null_mut(),
    };

    let tree_str = render_tree(root_str, if max_depth == 0 { 4 } else { max_depth });
    to_c_string(tree_str)
}

#[no_mangle]
pub extern "C" fn kodai_search_code(
    root: *const c_char,
    query: *const c_char,
    is_regex: bool,
    max_results: usize,
) -> *mut c_char {
    if root.is_null() || query.is_null() {
        return std::ptr::null_mut();
    }
    let root_str = match unsafe { CStr::from_ptr(root) }.to_str() {
        Ok(s) => s,
        Err(_) => return std::ptr::null_mut(),
    };
    let query_str = match unsafe { CStr::from_ptr(query) }.to_str() {
        Ok(s) => s,
        Err(_) => return std::ptr::null_mut(),
    };

    let results = search_code(
        root_str,
        query_str,
        is_regex,
        if max_results == 0 { 50 } else { max_results },
        None,
    );
    let json = serde_json::to_string(&results).unwrap_or_else(|_| "{}".to_string());
    to_c_string(json)
}

#[no_mangle]
pub extern "C" fn kodai_find_files(
    root: *const c_char,
    pattern: *const c_char,
    max_results: usize,
) -> *mut c_char {
    if root.is_null() || pattern.is_null() {
        return std::ptr::null_mut();
    }
    let root_str = match unsafe { CStr::from_ptr(root) }.to_str() {
        Ok(s) => s,
        Err(_) => return std::ptr::null_mut(),
    };
    let pat_str = match unsafe { CStr::from_ptr(pattern) }.to_str() {
        Ok(s) => s,
        Err(_) => return std::ptr::null_mut(),
    };

    let files = find_files(root_str, pat_str, if max_results == 0 { 100 } else { max_results });
    let json = serde_json::to_string(&files).unwrap_or_else(|_| "[]".to_string());
    to_c_string(json)
}

#[no_mangle]
pub extern "C" fn kodai_generate_diff(
    old_text: *const c_char,
    new_text: *const c_char,
    filename: *const c_char,
) -> *mut c_char {
    if old_text.is_null() || new_text.is_null() {
        return std::ptr::null_mut();
    }
    let old_s = unsafe { CStr::from_ptr(old_text) }.to_string_lossy();
    let new_s = unsafe { CStr::from_ptr(new_text) }.to_string_lossy();
    let fname = if filename.is_null() {
        "file".to_string()
    } else {
        unsafe { CStr::from_ptr(filename) }.to_string_lossy().to_string()
    };

    let diff = generate_unified_diff(&old_s, &new_s, &fname);
    let json = serde_json::to_string(&diff).unwrap_or_else(|_| "{}".to_string());
    to_c_string(json)
}

#[no_mangle]
pub extern "C" fn kodai_apply_surgical_edit(
    original: *const c_char,
    target: *const c_char,
    replacement: *const c_char,
    filename: *const c_char,
) -> *mut c_char {
    if original.is_null() || target.is_null() || replacement.is_null() {
        return std::ptr::null_mut();
    }
    let orig_s = unsafe { CStr::from_ptr(original) }.to_string_lossy();
    let targ_s = unsafe { CStr::from_ptr(target) }.to_string_lossy();
    let repl_s = unsafe { CStr::from_ptr(replacement) }.to_string_lossy();
    let fname = if filename.is_null() {
        "file".to_string()
    } else {
        unsafe { CStr::from_ptr(filename) }.to_string_lossy().to_string()
    };

    let res = apply_surgical_edit(&orig_s, &targ_s, &repl_s, &fname);
    let json = serde_json::to_string(&res).unwrap_or_else(|_| "{}".to_string());
    to_c_string(json)
}

#[no_mangle]
pub extern "C" fn kodai_execute_sandbox(
    cmd: *const c_char,
    cwd: *const c_char,
    timeout_ms: u64,
    root_pass: *const c_char,
) -> *mut c_char {
    if cmd.is_null() {
        return std::ptr::null_mut();
    }
    let cmd_s = unsafe { CStr::from_ptr(cmd) }.to_string_lossy();
    let cwd_s = if cwd.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(cwd) }.to_string_lossy())
    };
    let pass_s = if root_pass.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(root_pass) }.to_string_lossy())
    };

    let cwd_path = cwd_s.as_ref().map(|s| Path::new(s.as_ref()));
    let res = run_sandboxed_command(
        &cmd_s,
        cwd_path,
        if timeout_ms == 0 { 30_000 } else { timeout_ms },
        pass_s.as_deref(),
    );
    let json = serde_json::to_string(&res).unwrap_or_else(|_| "{}".to_string());
    to_c_string(json)
}

#[no_mangle]
pub extern "C" fn kodai_count_tokens(text: *const c_char) -> u32 {
    if text.is_null() {
        return 0;
    }
    let s = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    count_tokens(&s) as u32
}
