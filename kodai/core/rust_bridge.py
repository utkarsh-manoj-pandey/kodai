import ctypes
import json
import os
import subprocess
from pathlib import Path
from typing import Any, Dict, List, Optional

PROJECT_ROOT = Path(__file__).resolve().parent.parent.parent
LIB_PATH = PROJECT_ROOT / "target" / "release" / "libkodai_core.so"
BIN_PATH = PROJECT_ROOT / "target" / "release" / "kodai_native"

class RustBridge:
    def __init__(self):
        self._lib = None
        self._load_lib()

    def _load_lib(self):
        if LIB_PATH.exists():
            try:
                lib = ctypes.CDLL(str(LIB_PATH))

                # void kodai_free_string(char*)
                lib.kodai_free_string.argtypes = [ctypes.c_void_p]
                lib.kodai_free_string.restype = None

                # char* kodai_index_workspace(char*, size_t, size_t)
                lib.kodai_index_workspace.argtypes = [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_size_t]
                lib.kodai_index_workspace.restype = ctypes.c_void_p

                # char* kodai_render_tree(char*, size_t)
                lib.kodai_render_tree.argtypes = [ctypes.c_char_p, ctypes.c_size_t]
                lib.kodai_render_tree.restype = ctypes.c_void_p

                # char* kodai_search_code(char*, char*, bool, size_t)
                lib.kodai_search_code.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_bool, ctypes.c_size_t]
                lib.kodai_search_code.restype = ctypes.c_void_p

                # char* kodai_find_files(char*, char*, size_t)
                lib.kodai_find_files.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_size_t]
                lib.kodai_find_files.restype = ctypes.c_void_p

                # char* kodai_generate_diff(char*, char*, char*)
                lib.kodai_generate_diff.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p]
                lib.kodai_generate_diff.restype = ctypes.c_void_p

                # char* kodai_apply_surgical_edit(char*, char*, char*, char*)
                lib.kodai_apply_surgical_edit.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p]
                lib.kodai_apply_surgical_edit.restype = ctypes.c_void_p

                # char* kodai_execute_sandbox(char*, char*, uint64, char*)
                lib.kodai_execute_sandbox.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint64, ctypes.c_char_p]
                lib.kodai_execute_sandbox.restype = ctypes.c_void_p

                # uint32 kodai_count_tokens(char*)
                lib.kodai_count_tokens.argtypes = [ctypes.c_char_p]
                lib.kodai_count_tokens.restype = ctypes.c_uint32

                self._lib = lib
            except Exception as e:
                self._lib = None

    def _ptr_to_str(self, ptr) -> str:
        if not ptr:
            return ""
        try:
            val = ctypes.cast(ptr, ctypes.c_char_p).value
            res = val.decode("utf-8", errors="replace") if val else ""
            self._lib.kodai_free_string(ptr)
            return res
        except Exception:
            return ""

    def index_workspace(self, root: str, max_depth: int = 8, max_files: int = 50000) -> Dict[str, Any]:
        if self._lib:
            ptr = self._lib.kodai_index_workspace(
                root.encode("utf-8"), ctypes.c_size_t(max_depth), ctypes.c_size_t(max_files)
            )
            raw = self._ptr_to_str(ptr)
            if raw:
                try:
                    return json.loads(raw)
                except Exception:
                    pass
        # Fallback to binary
        if BIN_PATH.exists():
            out = subprocess.check_output([str(BIN_PATH), "index", root], text=True)
            return json.loads(out)
        return {"root": root, "total_files": 0, "entries": []}

    def render_tree(self, root: str, max_depth: int = 4) -> str:
        if self._lib:
            ptr = self._lib.kodai_render_tree(root.encode("utf-8"), ctypes.c_size_t(max_depth))
            return self._ptr_to_str(ptr)
        if BIN_PATH.exists():
            return subprocess.check_output([str(BIN_PATH), "tree", root], text=True)
        return f"{root}/\n"

    def search_code(self, root: str, query: str, is_regex: bool = False, max_results: int = 50) -> Dict[str, Any]:
        if self._lib:
            ptr = self._lib.kodai_search_code(
                root.encode("utf-8"), query.encode("utf-8"), is_regex, ctypes.c_size_t(max_results)
            )
            raw = self._ptr_to_str(ptr)
            if raw:
                try:
                    return json.loads(raw)
                except Exception:
                    pass
        if BIN_PATH.exists():
            cmd = [str(BIN_PATH), "search", root, query]
            if is_regex:
                cmd.append("--regex")
            out = subprocess.check_output(cmd, text=True)
            return json.loads(out)
        return {"query": query, "total_matches": 0, "matches": []}

    def find_files(self, root: str, pattern: str, max_results: int = 100) -> List[str]:
        if self._lib:
            ptr = self._lib.kodai_find_files(
                root.encode("utf-8"), pattern.encode("utf-8"), ctypes.c_size_t(max_results)
            )
            raw = self._ptr_to_str(ptr)
            if raw:
                try:
                    return json.loads(raw)
                except Exception:
                    pass
        if BIN_PATH.exists():
            out = subprocess.check_output([str(BIN_PATH), "find", root, pattern], text=True)
            return json.loads(out)
        return []

    def generate_diff(self, old_text: str, new_text: str, filename: str = "file") -> Dict[str, Any]:
        if self._lib:
            ptr = self._lib.kodai_generate_diff(
                old_text.encode("utf-8"), new_text.encode("utf-8"), filename.encode("utf-8")
            )
            raw = self._ptr_to_str(ptr)
            if raw:
                try:
                    return json.loads(raw)
                except Exception:
                    pass
        return {"filename": filename, "diff_text": "", "additions": 0, "deletions": 0}

    def apply_surgical_edit(self, original: str, target: str, replacement: str, filename: str = "file") -> Dict[str, Any]:
        if self._lib:
            ptr = self._lib.kodai_apply_surgical_edit(
                original.encode("utf-8"),
                target.encode("utf-8"),
                replacement.encode("utf-8"),
                filename.encode("utf-8"),
            )
            raw = self._ptr_to_str(ptr)
            if raw:
                try:
                    return json.loads(raw)
                except Exception:
                    pass
        # Fallback pure python replacement
        if original.count(target) == 1:
            mod = original.replace(target, replacement, 1)
            return {"success": True, "modified_content": mod, "error": None}
        return {"success": False, "modified_content": original, "error": "Target not found or not unique."}

    def execute_sandbox(
        self,
        cmd: str,
        cwd: Optional[str] = None,
        timeout_ms: int = 30000,
        root_pass: Optional[str] = None,
    ) -> Dict[str, Any]:
        if self._lib:
            cwd_b = cwd.encode("utf-8") if cwd else None
            pass_b = root_pass.encode("utf-8") if root_pass else None
            ptr = self._lib.kodai_execute_sandbox(
                cmd.encode("utf-8"), cwd_b, ctypes.c_uint64(timeout_ms), pass_b
            )
            raw = self._ptr_to_str(ptr)
            if raw:
                try:
                    return json.loads(raw)
                except Exception:
                    pass
        if BIN_PATH.exists():
            args = [str(BIN_PATH), "run", cmd]
            if cwd:
                args.extend(["--cwd", cwd])
            out = subprocess.check_output(args, text=True)
            return json.loads(out)
        return {"exit_code": -1, "stdout": "", "stderr": "Rust core unavailable", "duration_ms": 0, "risk_level": "Warn"}

    def count_tokens(self, text: str) -> int:
        if self._lib:
            return int(self._lib.kodai_count_tokens(text.encode("utf-8")))
        return max(1, len(text) // 4)

_bridge_instance: Optional[RustBridge] = None

def get_rust_bridge() -> RustBridge:
    global _bridge_instance
    if _bridge_instance is None:
        _bridge_instance = RustBridge()
    return _bridge_instance
