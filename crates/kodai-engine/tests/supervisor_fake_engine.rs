//! Integration tests for `EngineSupervisor` + `LocalEngineProvider` using this test
//! executable itself as a fake `llama-server` loopback sidecar when `--port` is passed.

// Integration test binary (`harness = false`) acting as both test runner and fake sidecar.
#![allow(clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

use futures_util::StreamExt;
use kodai_engine::{
    benchmark_provider, BackendKind, EngineEvent, EngineSupervisor, LocalEngineConfig,
    LocalEngineProvider, SupervisorConfig,
};
use kodai_providers::{
    CompletionRequest, Grammar, HealthStatus, LlmProvider, Message, Role, StreamEvent,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--port") {
        let port: u16 = args
            .get(pos + 1)
            .and_then(|s| s.parse().ok())
            .expect("valid --port");
        let api_key = args
            .iter()
            .position(|a| a == "--api-key-file")
            .and_then(|i| args.get(i + 1))
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| s.trim().to_string())
            .or_else(|| {
                args.iter()
                    .position(|a| a == "--api-key")
                    .and_then(|i| args.get(i + 1))
                    .cloned()
            })
            .unwrap_or_default();
        run_fake_engine(port, api_key).await;
        return;
    }

    run_supervisor_tests().await;
}

async fn run_fake_engine(port: u16, expected_key: String) {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("fake engine bind");
    let mut requests_served = 0_u32;

    loop {
        let Ok((mut sock, _)) = listener.accept().await else {
            break;
        };
        let expected = expected_key.clone();
        requests_served += 1;
        let crash_after_health =
            std::env::var("KODAI_FAKE_CRASH").as_deref() == Ok("1") && requests_served >= 2;

        tokio::spawn(async move {
            let mut buf = vec![0_u8; 16384];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let authorized = expected.is_empty()
                || req
                    .lines()
                    .any(|l| l.eq_ignore_ascii_case(&format!("authorization: Bearer {expected}")));

            if !authorized {
                let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 12\r\nConnection: close\r\n\r\nunauthorized";
                let _ = sock.write_all(resp.as_bytes()).await;
                return;
            }

            if first_line.starts_with("GET /health ") {
                let body = r#"{"status":"ok"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                if crash_after_health {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    std::process::exit(42);
                }
            } else if first_line.starts_with("POST /tokenize ") {
                let body = r#"{"tokens":[1,2,3,4,5]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            } else if first_line.starts_with("POST /v1/chat/completions ") {
                let body_part = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let has_json_schema = body_part.contains("json_schema");
                let content = if has_json_schema {
                    r#"{"tool":"finish","args":{"summary":"grammar ok"}}"#
                } else {
                    "hello from fake engine"
                };
                let chunk1 = serde_json::json!({
                    "choices": [{"delta": {"content": content}, "finish_reason": null}]
                });
                let chunk2 = serde_json::json!({
                    "choices": [{"delta": {}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 6}
                });
                let sse = format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n", chunk1, chunk2);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            } else {
                let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found";
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
    }
}

async fn run_supervisor_tests() {
    let exe = std::env::current_exe().expect("current_exe");

    // 1. Start supervisor, verify API key enforcement, streaming, grammar, tokenize, RSS, shutdown.
    let mut cfg = SupervisorConfig::new(exe.clone(), BackendKind::Cpu, PathBuf::from("dummy.gguf"));
    cfg.startup_timeout = Duration::from_secs(5);
    let mut sup = EngineSupervisor::start(cfg)
        .await
        .expect("start fake engine supervisor");
    let pid = sup.pid();

    // Wrong API key must be rejected with 401/Degraded.
    let bad_provider = LocalEngineProvider::new(LocalEngineConfig::new(
        sup.base_url(),
        "wrong-key".to_string(),
        "test-model".to_string(),
        4096,
    ))
    .expect("bad provider");
    assert!(matches!(
        bad_provider.health().await,
        HealthStatus::Degraded { .. }
    ));

    // Correct API key passes health, tokenize, grammar completion, and benchmark.
    let good_provider = LocalEngineProvider::new(LocalEngineConfig::new(
        sup.base_url(),
        sup.api_key().to_string(),
        "test-model".to_string(),
        4096,
    ))
    .expect("good provider");
    assert!(matches!(
        good_provider.health().await,
        HealthStatus::Healthy { .. }
    ));

    let tok = good_provider
        .count_tokens("hello world")
        .await
        .expect("tokenize");
    assert_eq!(tok.tokens, 5);
    assert!(!tok.approximate);

    let mut stream = good_provider
        .complete(CompletionRequest {
            messages: vec![Message::text(Role::User, "finish now")],
            grammar: Some(Grammar::JsonSchema(
                r#"{"type":"object","properties":{"tool":{"type":"string"}}}"#.to_string(),
            )),
            seed: Some(7),
            cache_key: Some("prefix-1".to_string()),
            cancellation: CancellationToken::new(),
            ..CompletionRequest::default()
        })
        .await
        .expect("complete with grammar");

    let mut text = String::new();
    let mut saw_done = false;
    while let Some(ev) = stream.next().await {
        match ev.expect("stream event") {
            StreamEvent::TextDelta(t) => text.push_str(&t),
            StreamEvent::Done { .. } => saw_done = true,
            _ => {}
        }
    }
    assert!(saw_done);
    assert!(text.contains("grammar ok"), "got: {text}");

    let bench = benchmark_provider(&good_provider, BackendKind::Cpu, "CPU".into(), 50, 0)
        .await
        .expect("benchmark");
    assert!(bench.tg_tok_s > 0.0);

    // RSS measurement works on running child.
    assert!(sup.rss_bytes().unwrap_or(0) > 0);

    let mut rx = sup.subscribe();
    sup.shutdown();
    let stopped = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("stop event recv")
        .expect("event");
    assert!(matches!(stopped, EngineEvent::Stopped));

    // Ensure child process is completely gone (no orphan).
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!process_exists(pid), "sidecar process {pid} still alive!");

    // 2. Drop safeguard test: dropping EngineSupervisor kills child process.
    let cfg2 = SupervisorConfig::new(exe.clone(), BackendKind::Cpu, PathBuf::from("dummy.gguf"));
    let sup2 = EngineSupervisor::start(cfg2)
        .await
        .expect("start second fake engine");
    let pid2 = sup2.pid();
    drop(sup2);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !process_exists(pid2),
        "dropped sidecar process {pid2} leaked as orphan!"
    );

    // 3. Crash-detection heartbeat test using KODAI_FAKE_CRASH=1.
    std::env::set_var("KODAI_FAKE_CRASH", "1");
    let mut cfg3 = SupervisorConfig::new(exe, BackendKind::Cpu, PathBuf::from("dummy.gguf"));
    cfg3.startup_timeout = Duration::from_secs(5);
    let mut sup3 = EngineSupervisor::start(cfg3)
        .await
        .expect("start crash test engine");
    let mut crash_rx = sup3.subscribe();
    let crashed = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            match crash_rx.recv().await {
                Ok(EngineEvent::Crashed { .. }) | Ok(EngineEvent::Oom { .. }) => break true,
                Ok(_) => continue,
                Err(_) => break false,
            }
        }
    })
    .await
    .unwrap_or(false);
    std::env::remove_var("KODAI_FAKE_CRASH");
    sup3.shutdown();
    assert!(crashed, "expected supervisor to emit Crashed event");

    println!("supervisor_fake_engine: all assertions passed");
}

fn process_exists(pid: u32) -> bool {
    let mut sys = sysinfo::System::new();
    let p = sysinfo::Pid::from_u32(pid);
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[p]), true);
    sys.process(p).is_some()
}
