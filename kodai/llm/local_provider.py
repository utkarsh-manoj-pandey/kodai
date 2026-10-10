import json
import uuid
from typing import Any, Dict, Iterator, List, Optional
import httpx
from .base import BaseLLMProvider, LLMResponse, ToolCall
from ..core.rust_bridge import get_rust_bridge

class LocalLLMProvider(BaseLLMProvider):
    def __init__(
        self,
        model_name: str = "qwen3-vl:4b-instruct-q4_K_M",
        base_url: str = "http://localhost:11434",
        provider_type: str = "ollama",
        hardware_mode: str = "cpu_gpu",
        gpu_layers: int = 24,
        **kwargs,
    ):
        super().__init__(model_name, **kwargs)
        self.base_url = base_url.rstrip("/")
        self.provider_type = provider_type.lower()
        self.hardware_mode = hardware_mode
        self.gpu_layers = gpu_layers
        self.bridge = get_rust_bridge()

    def _get_hardware_options(self) -> Dict[str, Any]:
        options = {}
        if self.hardware_mode == "cpu":
            options["num_gpu"] = 0
            options["num_thread"] = 6
        elif self.hardware_mode == "gpu":
            options["num_gpu"] = 999
        else:  # cpu_gpu
            options["num_gpu"] = self.gpu_layers
        return options

    def generate(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> LLMResponse:
        if self.provider_type == "ollama":
            return self._generate_ollama(messages, tools, temperature)
        else:
            return self._generate_openai_compat(messages, tools, temperature)

    def stream(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> Iterator[str]:
        if self.provider_type == "ollama":
            yield from self._stream_ollama(messages, tools, temperature)
        else:
            yield from self._stream_openai_compat(messages, tools, temperature)

    def _generate_ollama(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> LLMResponse:
        url = f"{self.base_url}/api/chat"
        payload: Dict[str, Any] = {
            "model": self.model_name,
            "messages": messages,
            "stream": False,
            "options": {
                "temperature": temperature,
                **self._get_hardware_options(),
            },
        }
        if tools:
            payload["tools"] = tools

        with httpx.Client(timeout=300.0) as client:
            resp = client.post(url, json=payload)
            resp.raise_for_status()
            data = resp.json()

        message = data.get("message", {})
        content = message.get("content", "")
        raw_tool_calls = message.get("tool_calls", [])

        tool_calls = []
        for tc in raw_tool_calls:
            func = tc.get("function", {})
            tool_calls.append(
                ToolCall(
                    id=str(uuid.uuid4())[:8],
                    name=func.get("name", ""),
                    arguments=func.get("arguments", {}),
                )
            )

        # Fallback manual parsing if model wrote tool calls in content
        if not tool_calls and "```json" in content:
            tool_calls = self._extract_json_tool_calls(content)

        in_tok = data.get("prompt_eval_count", self.bridge.count_tokens(str(messages)))
        out_tok = data.get("eval_count", self.bridge.count_tokens(content))

        return LLMResponse(
            content=content,
            tool_calls=tool_calls,
            input_tokens=in_tok,
            output_tokens=out_tok,
            model=self.model_name,
        )

    def _stream_ollama(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> Iterator[str]:
        url = f"{self.base_url}/api/chat"
        payload = {
            "model": self.model_name,
            "messages": messages,
            "stream": True,
            "options": {
                "temperature": temperature,
                **self._get_hardware_options(),
            },
        }
        if tools:
            payload["tools"] = tools

        with httpx.Client(timeout=300.0) as client:
            with client.stream("POST", url, json=payload) as response:
                response.raise_for_status()
                for line in response.iter_lines():
                    if not line:
                        continue
                    try:
                        chunk = json.loads(line)
                        msg = chunk.get("message", {})
                        part = msg.get("content", "")
                        if part:
                            yield part
                    except Exception:
                        pass

    def _generate_openai_compat(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> LLMResponse:
        url = f"{self.base_url}/v1/chat/completions"
        payload: Dict[str, Any] = {
            "model": self.model_name,
            "messages": messages,
            "temperature": temperature,
        }
        if tools:
            payload["tools"] = tools

        with httpx.Client(timeout=300.0) as client:
            resp = client.post(url, json=payload)
            resp.raise_for_status()
            data = resp.json()

        choice = data["choices"][0]
        message = choice["message"]
        content = message.get("content", "") or ""
        raw_tool_calls = message.get("tool_calls", [])

        tool_calls = []
        for tc in raw_tool_calls:
            func = tc.get("function", {})
            args = func.get("arguments", "{}")
            if isinstance(args, str):
                try:
                    args = json.loads(args)
                except Exception:
                    args = {}
            tool_calls.append(
                ToolCall(
                    id=tc.get("id", str(uuid.uuid4())[:8]),
                    name=func.get("name", ""),
                    arguments=args,
                )
            )

        usage = data.get("usage", {})
        return LLMResponse(
            content=content,
            tool_calls=tool_calls,
            input_tokens=usage.get("prompt_tokens", 0),
            output_tokens=usage.get("completion_tokens", 0),
            model=self.model_name,
        )

    def _stream_openai_compat(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> Iterator[str]:
        url = f"{self.base_url}/v1/chat/completions"
        payload = {
            "model": self.model_name,
            "messages": messages,
            "temperature": temperature,
            "stream": True,
        }
        with httpx.Client(timeout=120.0) as client:
            with client.stream("POST", url, json=payload) as response:
                response.raise_for_status()
                for line in response.iter_lines():
                    if line.startswith("data: "):
                        raw = line[6:].strip()
                        if raw == "[DONE]":
                            break
                        try:
                            obj = json.loads(raw)
                            delta = obj["choices"][0].get("delta", {})
                            text = delta.get("content", "")
                            if text:
                                yield text
                        except Exception:
                            pass

    def _extract_json_tool_calls(self, text: str) -> List[ToolCall]:
        calls = []
        import re
        blocks = re.findall(r"```json\s*(\{.*?\})\s*```", text, re.DOTALL)
        for b in blocks:
            try:
                data = json.loads(b)
                if "tool" in data and "arguments" in data:
                    calls.append(ToolCall(id=str(uuid.uuid4())[:8], name=data["tool"], arguments=data["arguments"]))
                elif "action" in data and "action_input" in data:
                    calls.append(ToolCall(id=str(uuid.uuid4())[:8], name=data["action"], arguments=data.get("action_input", {})))
            except Exception:
                pass
        return calls
