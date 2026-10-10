from pathlib import Path
from typing import Any, Dict, Optional
from .base import BaseTool, ToolResult
from ..core.rust_bridge import get_rust_bridge
from ..db.repository import Repository

class ReadFileTool(BaseTool):
    name = "read_file"
    description = "Read the contents of a file with optional line range (1-indexed)."
    parameters = {
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "Absolute or relative path to the file"},
            "start_line": {"type": "integer", "description": "Optional 1-indexed starting line"},
            "end_line": {"type": "integer", "description": "Optional 1-indexed ending line"},
        },
        "required": ["path"],
    }
    risk_level = "Safe"

    def execute(self, path: str, start_line: Optional[int] = None, end_line: Optional[int] = None) -> ToolResult:
        file_path = Path(path).resolve()
        if not file_path.exists():
            return ToolResult(success=False, output="", error=f"File not found: {path}")
        if file_path.is_dir():
            return ToolResult(success=False, output="", error=f"Path is a directory, not a file: {path}")

        try:
            content = file_path.read_text(encoding="utf-8", errors="replace")
            lines = content.splitlines(keepends=True)
            if start_line is not None or end_line is not None:
                s = max(1, start_line or 1) - 1
                e = min(len(lines), end_line or len(lines))
                sliced = "".join(lines[s:e])
                return ToolResult(success=True, output=sliced, data={"total_lines": len(lines), "shown": f"{s+1}-{e}"})
            return ToolResult(success=True, output=content, data={"total_lines": len(lines)})
        except Exception as e:
            return ToolResult(success=False, output="", error=str(e))

class WriteFileTool(BaseTool):
    name = "write_file"
    description = "Create or overwrite a file with given content. Saves snapshot for instant rollback."
    parameters = {
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "Path to file"},
            "content": {"type": "string", "description": "Full file content to write"},
        },
        "required": ["path", "content"],
    }
    risk_level = "Warn"

    def __init__(self, repo: Optional[Repository] = None):
        self.repo = repo or Repository()
        self.bridge = get_rust_bridge()

    def execute(self, path: str, content: str) -> ToolResult:
        file_path = Path(path).resolve()
        before_content = ""
        if file_path.exists() and file_path.is_file():
            try:
                before_content = file_path.read_text(encoding="utf-8", errors="replace")
            except Exception:
                pass

        try:
            file_path.parent.mkdir(parents=True, exist_ok=True)
            file_path.write_text(content, encoding="utf-8")

            diff = self.bridge.generate_diff(before_content, content, str(file_path.name))
            # Record snapshot in SQLite
            self.repo.record_file_snapshot(
                str(file_path),
                before_content,
                content,
                diff.get("diff_text", ""),
            )

            msg = f"Successfully wrote {len(content.encode('utf-8'))} bytes to {file_path.name}"
            return ToolResult(success=True, output=msg, data={"diff": diff.get("diff_text", "")})
        except Exception as e:
            return ToolResult(success=False, output="", error=str(e))

class EditFileTool(BaseTool):
    name = "edit_file"
    description = "Surgically edit a file by replacing a unique target text with replacement text. Generates diff and snapshot."
    parameters = {
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "Path to file to edit"},
            "target": {"type": "string", "description": "Exact text chunk to replace"},
            "replacement": {"type": "string", "description": "New replacement text"},
        },
        "required": ["path", "target", "replacement"],
    }
    risk_level = "Warn"

    def __init__(self, repo: Optional[Repository] = None):
        self.repo = repo or Repository()
        self.bridge = get_rust_bridge()

    def execute(self, path: str, target: str, replacement: str) -> ToolResult:
        file_path = Path(path).resolve()
        if not file_path.exists():
            return ToolResult(success=False, output="", error=f"File not found: {path}")

        try:
            original = file_path.read_text(encoding="utf-8", errors="replace")
            res = self.bridge.apply_surgical_edit(original, target, replacement, str(file_path.name))

            if not res.get("success", False):
                return ToolResult(
                    success=False,
                    output="",
                    error=res.get("error", "Failed to apply surgical edit."),
                )

            modified = res.get("modified_content", "")
            file_path.write_text(modified, encoding="utf-8")

            diff_data = res.get("diff") or self.bridge.generate_diff(original, modified, str(file_path.name))
            diff_text = diff_data.get("diff_text", "") if isinstance(diff_data, dict) else ""

            # Save snapshot to SQLite
            self.repo.record_file_snapshot(str(file_path), original, modified, diff_text)

            return ToolResult(
                success=True,
                output=f"Successfully edited {file_path.name}\n\n{diff_text}",
                data={"diff": diff_text},
            )
        except Exception as e:
            return ToolResult(success=False, output="", error=str(e))

class FileTreeTool(BaseTool):
    name = "file_tree"
    description = "Get an ultra-fast visual tree structure of the workspace directory powered by Rust."
    parameters = {
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "Directory path (defaults to current dir)"},
            "max_depth": {"type": "integer", "description": "Maximum tree depth (default 4)"},
        },
    }
    risk_level = "Safe"

    def __init__(self):
        self.bridge = get_rust_bridge()

    def execute(self, path: str = ".", max_depth: int = 4) -> ToolResult:
        try:
            tree_str = self.bridge.render_tree(path, max_depth)
            return ToolResult(success=True, output=tree_str)
        except Exception as e:
            return ToolResult(success=False, output="", error=str(e))

class RollbackFileTool(BaseTool):
    name = "rollback_file"
    description = "Instantly rollback a file to its previous state using SQLite snapshots."
    parameters = {
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "File path to rollback"},
        },
        "required": ["path"],
    }
    risk_level = "Warn"

    def __init__(self, repo: Optional[Repository] = None):
        self.repo = repo or Repository()

    def execute(self, path: str) -> ToolResult:
        file_path = Path(path).resolve()
        snap = self.repo.get_latest_snapshot(str(file_path))
        if not snap:
            return ToolResult(success=False, output="", error=f"No previous snapshot found in database for {path}")

        try:
            before_content = snap["before_content"]
            file_path.write_text(before_content, encoding="utf-8")
            return ToolResult(success=True, output=f"Successfully rolled back {file_path.name} to state before snapshot {snap['id'][:8]}")
        except Exception as e:
            return ToolResult(success=False, output="", error=str(e))
