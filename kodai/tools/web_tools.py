import re
from typing import Any, Dict, List, Optional
import httpx
from bs4 import BeautifulSoup
from .base import BaseTool, ToolResult
from ..db.repository import Repository

class WebSearchTool(BaseTool):
    name = "web_search"
    description = "Search the live web using DuckDuckGo search (ddgs) to get current documentation, latest library versions, and solutions."
    parameters = {
        "type": "object",
        "properties": {
            "query": {"type": "string", "description": "Search query terms"},
            "max_results": {"type": "integer", "description": "Maximum number of search results to return (default 5)"},
        },
        "required": ["query"],
    }
    risk_level = "Safe"

    def __init__(self, repo: Optional[Repository] = None):
        self.repo = repo or Repository()

    def execute(self, query: str, max_results: int = 5) -> ToolResult:
        # Check SQLite search cache first
        cached = self.repo.get_search_cache(query)
        if cached:
            return ToolResult(
                success=True,
                output=self._format_results(cached[:max_results]),
                data={"results": cached[:max_results], "cached": True},
            )

        results = []
        try:
            # Try ddgs or duckduckgo_search
            try:
                from duckduckgo_search import DDGS
            except ImportError:
                from ddgs import DDGS

            with DDGS() as ddgs:
                raw = list(ddgs.text(query, max_results=max_results))
                for item in raw:
                    results.append({
                        "title": item.get("title", ""),
                        "url": item.get("href", item.get("link", "")),
                        "snippet": item.get("body", item.get("snippet", "")),
                    })
        except Exception as e:
            # Fallback direct HTML query
            try:
                headers = {"User-Agent": "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36"}
                with httpx.Client(timeout=10.0, headers=headers) as client:
                    resp = client.get("https://html.duckduckgo.com/html/", params={"q": query})
                    if resp.status_code == 200:
                        soup = BeautifulSoup(resp.text, "html.parser")
                        for a in soup.select(".result__title .result__url")[:max_results]:
                            results.append({"title": a.get_text(strip=True), "url": a.get("href", ""), "snippet": ""})
            except Exception:
                return ToolResult(success=False, output="", error=f"Web search error: {str(e)}")

        if not results:
            return ToolResult(success=True, output=f"No web results found for '{query}'.")

        # Cache in SQLite
        self.repo.set_search_cache(query, results)

        return ToolResult(
            success=True,
            output=self._format_results(results),
            data={"results": results, "cached": False},
        )

    def _format_results(self, items: List[Dict[str, Any]]) -> str:
        lines = []
        for i, item in enumerate(items, 1):
            lines.append(f"{i}. {item.get('title')}\n   URL: {item.get('url')}\n   {item.get('snippet')}\n")
        return "\n".join(lines)

class FetchWebPageTool(BaseTool):
    name = "fetch_web_page"
    description = "Fetch and parse live web page content using BeautifulSoup, converting HTML to clean readable text."
    parameters = {
        "type": "object",
        "properties": {
            "url": {"type": "string", "description": "The HTTP/HTTPS URL of the web page to fetch"},
            "max_length": {"type": "integer", "description": "Max text characters to return (default 8000)"},
        },
        "required": ["url"],
    }
    risk_level = "Safe"

    def execute(self, url: str, max_length: int = 8000) -> ToolResult:
        headers = {
            "User-Agent": "Mozilla/5.0 (X11; Linux x86_64) KodaiCodingAgent/1.0",
            "Accept": "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        }
        try:
            with httpx.Client(timeout=15.0, headers=headers, follow_redirects=True) as client:
                resp = client.get(url)
                resp.raise_for_status()
                html = resp.text

            soup = BeautifulSoup(html, "html.parser")

            # Remove scripts, styles, header, footer, nav
            for tag in soup(["script", "style", "nav", "footer", "header", "noscript", "svg", "form"]):
                tag.decompose()

            # Extract title and body text
            title = soup.title.string.strip() if soup.title and soup.title.string else ""
            body_text = soup.get_text(separator="\n", strip=True)

            # Clean extra blank lines
            cleaned = re.sub(r"\n{3,}", "\n\n", body_text)
            if len(cleaned) > max_length:
                cleaned = cleaned[:max_length] + "\n... [Content truncated for context budget]"

            output = f"# {title}\nSource: {url}\n\n{cleaned}" if title else f"Source: {url}\n\n{cleaned}"
            return ToolResult(success=True, output=output, data={"title": title, "url": url, "length": len(cleaned)})
        except Exception as e:
            return ToolResult(success=False, output="", error=f"Failed to fetch {url}: {str(e)}")
