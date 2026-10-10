// Kodai Agent GUI — Client-Side Application Engine
(function () {
    let ws = null;
    let currentConversationId = null;
    let currentPlan = null;
    let activeRequestId = null;

    // DOM Elements
    const chatMessages = document.getElementById("chat-messages");
    const promptInput = document.getElementById("prompt-input");
    const btnSend = document.getElementById("btn-send");
    const selectAgentMode = document.getElementById("select-agent-mode");
    const selectSandboxMode = document.getElementById("select-sandbox-mode");
    const planEditor = document.getElementById("plan-content-editor");
    const planTitle = document.getElementById("plan-title");
    const planBadge = document.getElementById("plan-badge");
    const btnApprovePlan = document.getElementById("btn-approve-plan");
    const btnSavePlan = document.getElementById("btn-save-plan");
    const treeOutput = document.getElementById("workspace-tree-output");
    const modalPerm = document.getElementById("modal-permission");
    const labelActiveModel = document.getElementById("label-active-model");

    // Init WebSocket
    function connectWS() {
        const protocol = location.protocol === "https:" ? "wss:" : "ws:";
        const wsUrl = `${protocol}//${location.host}/ws`;
        ws = new WebSocket(wsUrl);

        ws.onopen = () => {
            console.log("[*] Connected to Kodai backend");
            loadConversations();
            loadSettings();
            refreshTree();
            fetchSystemStats();
        };

        ws.onmessage = (event) => {
            try {
                const msg = JSON.parse(event.data);
                handleServerMessage(msg);
            } catch (e) {
                console.error("WS Parse error:", e);
            }
        };

        ws.onclose = () => {
            console.warn("[!] Disconnected. Reconnecting in 2s...");
            setTimeout(connectWS, 2000);
        };
    }

    // Message handler
    function handleServerMessage(msg) {
        switch (msg.type) {
            case "conversation_created":
                currentConversationId = msg.conversation_id;
                loadConversations();
                break;

            case "thinking":
                showStepIndicator(msg.data.iteration);
                break;

            case "thought":
                appendThought(msg.data);
                break;

            case "token":
                appendToken(msg.data);
                break;

            case "tool_call":
                appendToolCall(msg.data);
                break;

            case "tool_result":
                updateToolResult(msg.data);
                break;

            case "plan_started":
                showNotification("Generating implementation plan...");
                break;

            case "plan_generated":
            case "waiting_plan_approval":
                currentPlan = msg.data;
                displayPlan(msg.data);
                if (msg.type === "waiting_plan_approval") {
                    switchTab("plan");
                    planBadge.classList.remove("hidden");
                }
                break;

            case "permission_prompt":
                showPermissionModal(msg);
                break;

            case "complete":
                removeStepIndicator();
                if (msg.data && msg.data.text) {
                    appendFinalMessage(msg.data.text);
                }
                break;

            case "conversation_loaded":
                renderConversationMessages(msg.messages);
                if (msg.latest_plan) {
                    currentPlan = msg.latest_plan;
                    displayPlan(msg.latest_plan);
                }
                break;

            case "settings_updated":
                applySettingsToUI(msg.settings);
                const notice = document.getElementById("settings-save-notice");
                notice.classList.remove("hidden");
                setTimeout(() => notice.classList.add("hidden"), 3000);
                break;
        }
    }

    // Send chat prompt
    function sendPrompt() {
        const text = promptInput.value.trim();
        if (!text || !ws || ws.readyState !== WebSocket.OPEN) return;

        appendUserMessage(text);
        promptInput.value = "";
        promptInput.style.height = "auto";

        const payload = {
            action: "chat",
            data: {
                query: text,
                conversation_id: currentConversationId,
                mode: selectAgentMode.value,
                permission_mode: selectSandboxMode.value,
            },
        };
        ws.send(JSON.stringify(payload));
    }

    // UI helpers
    function appendUserMessage(text) {
        const row = document.createElement("div");
        row.className = "message-row user";
        row.innerHTML = `<div class="message-bubble">${escapeHtml(text)}</div>`;
        chatMessages.appendChild(row);
        chatMessages.scrollTop = chatMessages.scrollHeight;
    }

    let activeAssistantBubble = null;

    function getOrCreateAssistantBubble() {
        if (!activeAssistantBubble) {
            const row = document.createElement("div");
            row.className = "message-row assistant";
            const bubble = document.createElement("div");
            bubble.className = "message-bubble";
            row.appendChild(bubble);
            chatMessages.appendChild(row);
            activeAssistantBubble = bubble;
        }
        return activeAssistantBubble;
    }

    function appendThought(thought) {
        const bubble = getOrCreateAssistantBubble();
        const box = document.createElement("div");
        box.className = "thought-box";
        box.textContent = "💭 " + thought;
        bubble.appendChild(box);
        chatMessages.scrollTop = chatMessages.scrollHeight;
    }

    function appendToken(token) {
        const bubble = getOrCreateAssistantBubble();
        const p = document.createElement("div");
        p.innerHTML = formatMarkdown(token);
        bubble.appendChild(p);
        chatMessages.scrollTop = chatMessages.scrollHeight;
    }

    function appendFinalMessage(text) {
        const bubble = getOrCreateAssistantBubble();
        bubble.innerHTML = formatMarkdown(text);
        activeAssistantBubble = null;
        chatMessages.scrollTop = chatMessages.scrollHeight;
    }

    function appendToolCall(data) {
        const bubble = getOrCreateAssistantBubble();
        const card = document.createElement("div");
        card.id = `tool-${data.id}`;
        card.className = "tool-card";
        card.innerHTML = `
            <div class="tool-header">
                <span>⚡</span>
                <span class="tool-name">${data.name}</span>
                <span class="tool-status">Running...</span>
            </div>
            <div class="tool-body">${escapeHtml(JSON.stringify(data.arguments, null, 2))}</div>
        `;
        bubble.appendChild(card);
        chatMessages.scrollTop = chatMessages.scrollHeight;
    }

    function updateToolResult(data) {
        const card = document.getElementById(`tool-${data.id}`);
        if (!card) return;
        const statusEl = card.querySelector(".tool-status");
        statusEl.textContent = data.success ? `✓ Done (${data.duration_ms}ms)` : "✗ Failed";
        statusEl.className = `tool-status ${data.success ? "success" : "error"}`;

        const bodyEl = card.querySelector(".tool-body");
        bodyEl.textContent = data.output;
        chatMessages.scrollTop = chatMessages.scrollHeight;
    }

    let stepIndicator = null;
    function showStepIndicator(iteration) {
        if (!stepIndicator) {
            stepIndicator = document.createElement("div");
            stepIndicator.className = "step-indicator";
            stepIndicator.style.cssText = "font-size: 11px; color: var(--text-muted); font-style: italic;";
            chatMessages.appendChild(stepIndicator);
        }
        stepIndicator.textContent = `• Agent step ${iteration} reasoning...`;
        chatMessages.scrollTop = chatMessages.scrollHeight;
    }

    function removeStepIndicator() {
        if (stepIndicator) {
            stepIndicator.remove();
            stepIndicator = null;
        }
    }

    // Plan inspector
    function displayPlan(plan) {
        planTitle.textContent = plan.title || "Implementation Strategy";
        planEditor.value = plan.content || "";
        const statusBadge = document.getElementById("plan-status-badge");
        statusBadge.textContent = (plan.status || "draft").toUpperCase();
        statusBadge.style.color = plan.status === "approved" ? "var(--accent-green)" : "var(--accent-amber)";
    }

    // Approve Plan
    btnApprovePlan.addEventListener("click", () => {
        if (!currentPlan) return;
        const payload = {
            action: "approve_plan",
            data: {
                plan_id: currentPlan.id,
                conversation_id: currentConversationId,
                content: planEditor.value,
            },
        };
        ws.send(JSON.stringify(payload));
        switchTab("chat");
        planBadge.classList.add("hidden");
        activeAssistantBubble = null;
        showNotification("Plan approved! Execution commenced.");
    });

    btnSavePlan.addEventListener("click", () => {
        if (!currentPlan) return;
        currentPlan.content = planEditor.value;
        showNotification("Plan draft saved.");
    });

    // Permission Modal
    function showPermissionModal(msg) {
        activeRequestId = msg.request_id;
        document.getElementById("modal-perm-tool").textContent = msg.tool_name;
        document.getElementById("modal-perm-risk").textContent = msg.risk_level;
        document.getElementById("modal-perm-details").textContent = msg.action_details;
        modalPerm.classList.remove("hidden");
    }

    modalPerm.querySelectorAll(".btn-perm").forEach((btn) => {
        btn.addEventListener("click", () => {
            const decision = btn.dataset.decision;
            modalPerm.classList.add("hidden");
            if (activeRequestId && ws) {
                ws.send(JSON.stringify({
                    action: "permission_response",
                    data: {
                        request_id: activeRequestId,
                        decision: decision,
                    },
                }));
                activeRequestId = null;
            }
        });
    });

    // Tab Switching
    function switchTab(tabId) {
        document.querySelectorAll(".nav-item").forEach((b) => b.classList.remove("active"));
        document.querySelectorAll(".tab-pane").forEach((p) => p.classList.remove("active"));

        const targetBtn = document.querySelector(`.nav-item[data-tab="${tabId}"]`);
        const targetPane = document.getElementById(`tab-${tabId}`);
        if (targetBtn) targetBtn.classList.add("active");
        if (targetPane) targetPane.classList.add("active");
    }

    document.querySelectorAll(".nav-item").forEach((btn) => {
        btn.addEventListener("click", () => switchTab(btn.dataset.tab));
    });

    // Quick mode click in welcome card
    document.querySelectorAll(".mode-card").forEach((card) => {
        card.addEventListener("click", () => {
            selectAgentMode.value = card.dataset.mode;
            promptInput.focus();
        });
    });

    // Navigation & Sessions
    document.getElementById("btn-new-chat").addEventListener("click", () => {
        if (ws) {
            ws.send(JSON.stringify({ action: "new_conversation" }));
            chatMessages.innerHTML = "";
            activeAssistantBubble = null;
            currentPlan = null;
            planEditor.value = "";
            switchTab("chat");
        }
    });

    async function loadConversations() {
        try {
            const res = await fetch("/api/conversations");
            const convs = await res.json();
            const listEl = document.getElementById("conversations-list");
            listEl.innerHTML = "";
            convs.forEach((c) => {
                const item = document.createElement("div");
                item.className = `conv-item ${c.id === currentConversationId ? "active" : ""}`;
                item.textContent = c.title || "Session " + c.id.slice(0, 6);
                item.addEventListener("click", () => {
                    currentConversationId = c.id;
                    chatMessages.innerHTML = "";
                    activeAssistantBubble = null;
                    ws.send(JSON.stringify({
                        action: "load_conversation",
                        data: { conversation_id: c.id },
                    }));
                    loadConversations();
                });
                listEl.appendChild(item);
            });
        } catch (e) {
            console.error(e);
        }
    }

    function renderConversationMessages(msgs) {
        chatMessages.innerHTML = "";
        msgs.forEach((m) => {
            const row = document.createElement("div");
            row.className = `message-row ${m.role}`;
            row.innerHTML = `<div class="message-bubble">${formatMarkdown(m.content)}</div>`;
            chatMessages.appendChild(row);
        });
        chatMessages.scrollTop = chatMessages.scrollHeight;
    }

    // Refresh Tree
    async function refreshTree() {
        try {
            const res = await fetch("/api/workspace/tree");
            const data = await res.json();
            treeOutput.textContent = data.tree;
        } catch (e) {
            treeOutput.textContent = "Failed to load directory tree.";
        }
    }
    document.getElementById("btn-refresh-tree").addEventListener("click", refreshTree);

    // Settings
    async function loadSettings() {
        try {
            const res = await fetch("/api/settings");
            const cfg = await res.json();
            applySettingsToUI(cfg);
        } catch (e) {
            console.error(e);
        }
    }

    function applySettingsToUI(cfg) {
        if (cfg.theme) {
            document.getElementById("setting-theme").value = cfg.theme;
            applyTheme(cfg.theme);
        }
        if (cfg.font_family) {
            document.getElementById("setting-font").value = cfg.font_family;
            applyFont(cfg.font_family);
        }
        if (cfg.context_size) document.getElementById("setting-context-size").value = cfg.context_size;
        if (cfg.inference_hardware) document.getElementById("setting-hardware").value = cfg.inference_hardware;
        if (cfg.gpu_layers) document.getElementById("setting-gpu-layers").value = cfg.gpu_layers;
        if (cfg.local_llm_provider) document.getElementById("setting-local-provider").value = cfg.local_llm_provider;
        if (cfg.local_llm_model) document.getElementById("setting-local-model").value = cfg.local_llm_model;
        if (cfg.local_llm_url) document.getElementById("setting-local-url").value = cfg.local_llm_url;
        if (cfg.active_llm_type) document.getElementById("setting-active-llm").value = cfg.active_llm_type;
        if (cfg.cloud_llm_provider) document.getElementById("setting-cloud-provider").value = cfg.cloud_llm_provider;
        if (cfg.cloud_llm_model) document.getElementById("setting-cloud-model").value = cfg.cloud_llm_model;
        if (cfg.cloud_api_key) document.getElementById("setting-cloud-key").value = cfg.cloud_api_key;
        if (cfg.agent_mode) selectAgentMode.value = cfg.agent_mode;
        if (cfg.permission_mode) selectSandboxMode.value = cfg.permission_mode;

        const isLocal = (cfg.active_llm_type || "local") === "local";
        const m = isLocal ? cfg.local_llm_model : cfg.cloud_llm_model;
        labelActiveModel.textContent = `${isLocal ? "Local" : "Cloud"} (${m || "Qwen"})`;
    }

    document.getElementById("btn-save-settings").addEventListener("click", () => {
        const payload = {
            action: "update_settings",
            data: {
                theme: document.getElementById("setting-theme").value,
                font_family: document.getElementById("setting-font").value,
                context_size: parseInt(document.getElementById("setting-context-size").value),
                inference_hardware: document.getElementById("setting-hardware").value,
                gpu_layers: parseInt(document.getElementById("setting-gpu-layers").value),
                local_llm_provider: document.getElementById("setting-local-provider").value,
                local_llm_model: document.getElementById("setting-local-model").value,
                local_llm_url: document.getElementById("setting-local-url").value,
                active_llm_type: document.getElementById("setting-active-llm").value,
                cloud_llm_provider: document.getElementById("setting-cloud-provider").value,
                cloud_llm_model: document.getElementById("setting-cloud-model").value,
                cloud_api_key: document.getElementById("setting-cloud-key").value,
                root_password: document.getElementById("setting-root-pass").value,
                agent_mode: selectAgentMode.value,
                permission_mode: selectSandboxMode.value,
            },
        };
        ws.send(JSON.stringify(payload));
    });

    // Theme & Font Change Listeners
    document.getElementById("setting-theme").addEventListener("change", (e) => applyTheme(e.target.value));
    document.getElementById("setting-font").addEventListener("change", (e) => applyFont(e.target.value));

    function applyTheme(name) {
        document.body.className = "";
        const map = {
            "Midnight Cyber": "theme-midnight",
            "Dark Obsidian": "theme-obsidian",
            "Nord Aurora": "theme-nord",
            "Neon Glass": "theme-neon",
            "Sunset Amber": "theme-sunset",
        };
        document.body.classList.add(map[name] || "theme-midnight");
    }

    function applyFont(name) {
        document.body.style.fontFamily = `'${name}', monospace, sans-serif`;
    }

    // Hardware Stats Polling
    async function fetchSystemStats() {
        try {
            const res = await fetch("/api/status");
            const data = await res.json();
            document.getElementById("stat-ram").textContent = `${data.ram_used_mb} / ${data.ram_total_mb} MB (${data.ram_percent}%)`;
            document.getElementById("bar-ram").style.width = `${data.ram_percent}%`;
            document.getElementById("stat-gpu").textContent = data.gpu_info !== "N/A" ? data.gpu_info : `CPU ${data.cpu_percent}%`;
        } catch (e) {}
    }
    setInterval(fetchSystemStats, 3000);

    // Prompt input event listeners
    btnSend.addEventListener("click", sendPrompt);
    promptInput.addEventListener("keydown", (e) => {
        if (e.key === "Enter" && !e.shiftKey) {
            e.preventDefault();
            sendPrompt();
        }
    });

    // Markdown Formatter (clean, lightweight regex parser)
    function formatMarkdown(text) {
        if (!text) return "";
        let escaped = escapeHtml(text);

        // Code blocks
        escaped = escaped.replace(/```([a-zA-Z0-9_-]*)\n([\s\S]*?)```/g, (m, lang, code) => {
            return `<pre><code class="language-${lang}">${code}</code></pre>`;
        });

        // Inline code
        escaped = escaped.replace(/`([^`]+)`/g, "<code>$1</code>");

        // Headers
        escaped = escaped.replace(/^### (.*$)/gim, "<h3>$1</h3>");
        escaped = escaped.replace(/^## (.*$)/gim, "<h2>$1</h2>");
        escaped = escaped.replace(/^# (.*$)/gim, "<h1>$1</h1>");

        // Bold & Italic
        escaped = escaped.replace(/\*\*(.*?)\*\*/g, "<strong>$1</strong>");
        escaped = escaped.replace(/\*(.*?)\*/g, "<em>$1</em>");

        // Blockquotes
        escaped = escaped.replace(/^\> (.*$)/gim, "<blockquote>$1</blockquote>");

        // Line breaks
        escaped = escaped.replace(/\n/g, "<br>");
        return escaped;
    }

    function escapeHtml(str) {
        return str
            .replace(/&/g, "&amp;")
            .replace(/</g, "&lt;")
            .replace(/>/g, "&gt;")
            .replace(/"/g, "&quot;")
            .replace(/'/g, "&#039;");
    }

    function showNotification(text) {
        const n = document.createElement("div");
        n.style.cssText = "position:fixed;bottom:20px;right:20px;background:var(--accent-cyan);color:#000;padding:10px 18px;border-radius:6px;font-weight:600;font-size:12px;z-index:99999;box-shadow:0 4px 12px rgba(0,0,0,0.5);";
        n.textContent = text;
        document.body.appendChild(n);
        setTimeout(() => n.remove(), 3000);
    }

    // Start
    connectWS();
})();
