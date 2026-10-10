from .base import BaseTool, ToolRegistry, ToolResult
from .file_tools import EditFileTool, FileTreeTool, ReadFileTool, RollbackFileTool, WriteFileTool
from .git_tools import GitDiffTool, GitStatusTool
from .search_tools import FindFilesTool, SearchCodeTool
from .terminal_tools import ExecuteCommandTool, RunTestsTool
from .web_tools import FetchWebPageTool, WebSearchTool

def get_default_registry() -> ToolRegistry:
    registry = ToolRegistry()
    registry.register(ReadFileTool())
    registry.register(WriteFileTool())
    registry.register(EditFileTool())
    registry.register(FileTreeTool())
    registry.register(RollbackFileTool())
    registry.register(SearchCodeTool())
    registry.register(FindFilesTool())
    registry.register(ExecuteCommandTool())
    registry.register(RunTestsTool())
    registry.register(WebSearchTool())
    registry.register(FetchWebPageTool())
    registry.register(GitStatusTool())
    registry.register(GitDiffTool())
    return registry
