import json
import uuid
from typing import Any, Dict, Iterator, List, Optional
import httpx
from .base import BaseLLMProvider, LLMResponse, ToolCall
from ..core.rust_bridge import get_rust_bridge

class CloudLLMProvider(BaseLLMProvider):
    PROVIDER_ENDPOINTS = {
        "openai": "https://api.openai.com/v1",
        "openrouter": "https://openrouter.ai/api/v1",
        "groq": "https://api.groq.com/openai/v1",
        "deepseek": "https://api.deepseek.com",
        "mistral": "https://api.mistral.ai/v1",
        "anthropic": "https://api.anthropic.com/v1",
        "gemini": "https://generativelanguage.googleapis.com/v1beta",
    }

    def __init__(
        self,
        provider: str = "gemini",
        model_name: str = "gemini-2.5-flash",
        api_key: str = "",
        base_url: Optional[str] = None,
        **kwargs,
    ):
        super().__init__(model_name, **kwargs)
        self.provider = provider.lower()
        self.api_key = api_key
        self.base_url = (base_url or self.PROVIDER_ENDPOINTS.get(self.provider, "https://api.openai.com/v1")).rstrip("/")
        self.bridge = get_rust_bridge()

    def generate(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> LLMResponse:
        if self.provider == "anthropic":
            return self._generate_anthropic(messages, tools, temperature)
        elif self.provider == "gemini":
            return self._generate_gemini(messages, tools, temperature)
        else:
            return self._generate_openai_compatible(messages, tools, temperature)

    def stream(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> Iterator[str]:
        if self.provider == "anthropic":
            yield from self._stream_anthropic(messages, tools, temperature)
        elif self.provider == "gemini":
            yield from self._stream_gemini(messages, tools, temperature)
        else:
            yield from self._stream_openai_compatible(messages, tools, temperature)

    # ----------------- OPENAI-COMPATIBLE (OpenAI, OpenRouter, Groq, DeepSeek, Mistral) -----------------
    def _generate_openai_compatible(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> LLMResponse:
        url = f"{self.base_url}/chat/completions"
        headers = {
            "Authorization": f"Bearer {self.api_key}",
            "Content-Type": "application/json",
        }
        if self.provider == "openrouter":
            headers["HTTP-Referer"] = "https://kodai.local"
            headers["X-Title"] = "Kodai Agent"

        payload: Dict[str, Any] = {
            "model": self.model_name,
            "messages": messages,
            "temperature": temperature,
        }
        if tools:
            payload["tools"] = tools

        with httpx.Client(timeout=120.0) as client:
            resp = client.post(url, headers=headers, json=payload)
            resp.raise_for_status()
            data = resp.json()

        choice = data["choices"][0]
        message = choice.get("message", {})
        content = message.get("content", "") or ""
        raw_tools = message.get("tool_calls", [])

        tool_calls = []
        for tc in raw_tools:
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

    def _stream_openai_compatible(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> Iterator[str]:
        url = f"{self.base_url}/chat/completions"
        headers = {
            "Authorization": f"Bearer {self.api_key}",
            "Content-Type": "application/json",
        }
        payload = {
            "model": self.model_name,
            "messages": messages,
            "temperature": temperature,
            "stream": True,
        }
        with httpx.Client(timeout=120.0) as client:
            with client.stream("POST", url, headers=headers, json=payload) as response:
                response.raise_for_status()
                for line in response.iter_lines():
                    if line.startswith("data: "):
                        raw = line[6:].strip()
                        if raw == "[DONE]":
                            break
                        try:
                            obj = json.loads(raw)
                            delta = obj["choices"][0].get("delta", {})
                            chunk = delta.get("content", "")
                            if chunk:
                                yield chunk
                        except Exception:
                            pass

    # ----------------- ANTHROPIC -----------------
    def _generate_anthropic(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> LLMResponse:
        url = f"{self.base_url}/messages"
        headers = {
            "x-api-key": self.api_key,
            "anthropic-version": "2023-06-01",
            "content-type": "application/json",
        }
        # Separate system message
        system_content = ""
        user_assistant_messages = []
        for m in messages:
            if m.get("role") == "system":
                system_content += m.get("content", "") + "\n"
            else:
                user_assistant_messages.append({"role": m["role"], "content": m["content"]})

        payload: Dict[str, Any] = {
            "model": self.model_name,
            "max_tokens": 4096,
            "messages": user_assistant_messages,
            "temperature": temperature,
        }
        if system_content:
            payload["system"] = system_content.strip()

        with httpx.Client(timeout=120.0) as client:
            resp = client.post(url, headers=headers, json=payload)
            resp.raise_for_status()
            data = resp.json()

        content = ""
        tool_calls = []
        for block in data.get("content", []):
            if block.get("type") == "text":
                content += block.get("text", "")
            elif block.get("type") == "tool_use":
                tool_calls.append(
                    ToolCall(
                        id=block.get("id", str(uuid.uuid4())[:8]),
                        name=block.get("name", ""),
                        arguments=block.get("input", {}),
                    )
                )

        usage = data.get("usage", {})
        return LLMResponse(
            content=content,
            tool_calls=tool_calls,
            input_tokens=usage.get("input_tokens", 0),
            output_tokens=usage.get("output_tokens", 0),
            model=self.model_name,
        )

    def _stream_anthropic(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> Iterator[str]:
        # Fallback to non-stream chunks or standard SSE
        res = self._generate_anthropic(messages, tools, temperature)
        yield res.content

    # ----------------- GOOGLE GEMINI -----------------
    def _generate_gemini(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> LLMResponse:
        model_name = self.model_name if self.model_name.startswith("models/") else f"models/{self.model_name}"
        url = f"{self.base_url}/{model_name}:generateContent?key={self.api_key}"

        contents = []
        system_instruction = None
        for m in messages:
            role = m.get("role")
            text = m.get("content", "")
            if role == "system":
                system_instruction = {"parts": [{"text": text}]}
            else:
                gemini_role = "user" if role == "user" else "model"
                contents.append({"role": gemini_role, "parts": [{"text": text}]})

        payload: Dict[str, Any] = {
            "contents": contents,
            "generationConfig": {"temperature": temperature},
        }
        if system_instruction:
            payload["systemInstruction"] = system_instruction

        with httpx.Client(timeout=120.0) as client:
            resp = client.post(url, json=payload)
            resp.raise_for_status()
            data = resp.json()

        candidates = data.get("candidates", [])
        content = ""
        tool_calls = []
        if candidates:
            parts = candidates[0].get("content", {}).get("parts", [])
            for p in parts:
                if "text" in p:
                    content += p["text"]
                if "functionCall" in p:
                    fc = p["functionCall"]
                    tool_calls.append(
                        ToolCall(
                            id=str(uuid.uuid4())[:8],
                            name=fc.get("name", ""),
                            arguments=fc.get("args", {}),
                        )
                    )

        usage = data.get("usageMetadata", {})
        return LLMResponse(
            content=content,
            tool_calls=tool_calls,
            input_tokens=usage.get("promptTokenCount", 0),
            output_tokens=usage.get("candidatesTokenCount", 0),
            model=self.model_name,
        )

    def _stream_gemini(
        self,
        messages: List[Dict[str, str]],
        tools: Optional[List[Dict[str, Any]]] = None,
        temperature: float = 0.2,
    ) -> Iterator[str]:
        # For simplicity and robust parsing, call generate and yield
        res = self._generate_gemini(messages, tools, temperature)
        yield res.content
