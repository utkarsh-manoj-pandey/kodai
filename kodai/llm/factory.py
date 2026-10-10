from typing import Optional
from .base import BaseLLMProvider
from .local_provider import LocalLLMProvider
from .cloud_provider import CloudLLMProvider
from ..core.config import get_config

def get_llm_provider(
    llm_type: Optional[str] = None,
    provider: Optional[str] = None,
    model: Optional[str] = None,
    api_key: Optional[str] = None,
    hardware: Optional[str] = None,
) -> BaseLLMProvider:
    config = get_config()
    active_type = llm_type or config.get("active_llm_type", "local")

    if active_type == "local":
        local_prov = provider or config.get("local_llm_provider", "ollama")
        local_model = model or config.get("local_llm_model", "qwen3-vl:4b-instruct-q4_K_M")
        local_url = config.get("local_llm_url", "http://localhost:11434")
        hw_mode = hardware or config.get("inference_hardware", "cpu_gpu")
        gpu_layers = int(config.get("gpu_layers", 24))

        return LocalLLMProvider(
            model_name=local_model,
            base_url=local_url,
            provider_type=local_prov,
            hardware_mode=hw_mode,
            gpu_layers=gpu_layers,
        )
    else:
        cloud_prov = provider or config.get("cloud_llm_provider", "gemini")
        cloud_model = model or config.get("cloud_llm_model", "gemini-2.5-flash")
        key = api_key or config.get("cloud_api_key", "")
        base_url = config.get("cloud_base_url", None)

        return CloudLLMProvider(
            provider=cloud_prov,
            model_name=cloud_model,
            api_key=key,
            base_url=base_url if base_url else None,
        )
