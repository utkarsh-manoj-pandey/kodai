from typing import Any, Dict, Optional
from pathlib import Path
from ..db.repository import Repository

class Config:
    DEFAULTS = {
        # Appearance
        "theme": "Midnight Cyber",
        "font_family": "JetBrains Mono",
        "font_size": 14,
        # Agent behavior
        "agent_mode": "planning_execution",  # planning, execution, planning_execution
        "permission_mode": "permissions",    # permissions, run_freely
        "context_size": 16384,
        "max_iterations": 25,
        # Hardware Inference
        "inference_hardware": "cpu_gpu",     # cpu, cpu_gpu, gpu
        "gpu_layers": 24,                    # 0 for CPU, 1-32 for CPU+GPU, 999 for full GPU
        # Local LLM
        "active_llm_type": "local",          # local, cloud
        "local_llm_provider": "ollama",      # ollama, llama_server, custom
        "local_llm_url": "http://localhost:11434",
        "local_llm_model": "qwen3-vl:4b-instruct-q4_K_M",
        # Cloud LLM
        "cloud_llm_provider": "gemini",      # openai, anthropic, gemini, openrouter, groq, deepseek, mistral
        "cloud_llm_model": "gemini-2.5-flash",
        "cloud_api_key": "",
        "cloud_base_url": "",
        # Security & Root
        "root_password": "",
        # Workspace
        "workspace_root": str(Path.cwd()),
    }

    def __init__(self, repo: Optional[Repository] = None):
        self.repo = repo or Repository()
        self._ensure_defaults()

    def _ensure_defaults(self):
        for key, val in self.DEFAULTS.items():
            if self.repo.get_setting(key) is None:
                self.repo.set_setting(key, val)

    def get(self, key: str, default: Any = None) -> Any:
        val = self.repo.get_setting(key)
        if val is None:
            return self.DEFAULTS.get(key, default)
        return val

    def set(self, key: str, value: Any):
        self.repo.set_setting(key, value)

    def to_dict(self) -> Dict[str, Any]:
        all_settings = self.repo.get_all_settings()
        merged = dict(self.DEFAULTS)
        merged.update(all_settings)
        return merged

_global_config: Optional[Config] = None

def get_config() -> Config:
    global _global_config
    if _global_config is None:
        _global_config = Config()
    return _global_config
