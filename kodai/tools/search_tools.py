from typing import Any, Dict, Optional
from .base import BaseTool, ToolResult
from ..core.rust_bridge import get_rust_bridge

class SearchCodeTool(BaseTool):
    name = "search_code"
    description = "Ultra-fast regex or literal string search across all workspace files powered by Rust engine."
    parameters = {
        "type": "object",
        "properties": {
            "query": {"type": "string", "description": "Search pattern or string to locate"},
            "path": {"type": "string", "description": "Search root directory (default '.')"},
            "is_regex": {"type": "boolean", "description": "Whether query is a regular expression (default false)"},
            "max_results": {"type": "integer", "description": "Maximum number of results to return (default 50)"},
        },
        "required": ["query"],
    }
    risk_level = "Safe"

    def __init__(self):
        self.bridge = get_rust_bridge()

    def execute(self, query: str, path: str = ".", is_regex: bool = False, max_results: int = 50) -> ToolResult:
        try:
            res = self.bridge.search_code(path, query, is_regex, max_results)
            matches = res.get("matches", [])
            if not matches:
                return ToolResult(success=True, output=f"No matches found for '{query}'.", data=res)

            output_lines = [f"Found {len(matches)} matches for '{query}':"]
            for m in matches:
                output_lines.append(f"{m['relative_path']}:{m['line_number']}: {m['line_content']}")

            return ToolResult(success=True, output="\n".join(output_lines), data=res)
        except Exception as e:
            return ToolResult(success=False, output="", error=str(e))

class FindFilesTool(BaseTool):
    name = "find_files"
    description = "Find file paths in workspace matching a pattern or substring using the native Rust finder."
    parameters = {
        "type": "object",
        "properties": {
            "pattern": {"type": "string", "description": "File name pattern or substring (e.g. '*.rs' or 'models')"},
            "path": {"type": "string", "description": "Search root directory (default '.')"},
            "max_results": {"type": "integer", "description": "Max files to return (default 100)"},
        },
        "required": ["pattern"],
    }
    risk_level = "Safe"

    def __init__(self):
        self.bridge = get_rust_bridge()

    def execute(self, pattern: str, path: str = ".", max_results: int = 100) -> ToolResult:
        try:
            files = self.bridge.find_files(path, pattern, max_results)
            if not files:
                return ToolResult(success=True, output=f"No files matching pattern '{pattern}'.")
            return ToolResult(success=True, output="\n".join(files), data={"files": files})
        except Exception as e:
            return ToolResult(success=False, output="", error=str(e))
