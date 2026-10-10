use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum RiskLevel {
    Safe,
    Warn,
    Critical,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub risk_level: RiskLevel,
}

/// Classify command into Safe, Warn, or Critical
pub fn classify_command_risk(cmd: &str) -> RiskLevel {
    let lower = cmd.trim().to_lowercase();
    let parts: Vec<&str> = lower.split_whitespace().collect();
    if parts.is_empty() {
        return RiskLevel::Safe;
    }

    let bin = parts[0];

    // Explicit critical keywords
    if lower.contains("rm ")
        || lower.contains("rmdir")
        || lower.contains("mkfs")
        || lower.contains("dd if=")
        || lower.contains("chmod -r")
        || lower.contains("chown -r")
        || lower.contains("kill -9")
        || lower.contains("shutdown")
        || lower.contains("reboot")
        || lower.contains(":(){ :|:& };:")
        || lower.contains("git reset --hard")
        || lower.contains("git push")
        || lower.contains("git clean")
        || lower.contains("sudo")
        || lower.contains("su -")
    {
        return RiskLevel::Critical;
    }

    // Network modifications or system package changes
    if bin == "apt" || bin == "apt-get" || bin == "pacman" || bin == "dnf" || bin == "yum" || bin == "curl" || bin == "wget" {
        return RiskLevel::Critical;
    }

    // Harmless inspect commands
    if matches!(
        bin,
        "cat"
            | "ls"
            | "grep"
            | "find"
            | "which"
            | "echo"
            | "pwd"
            | "head"
            | "tail"
            | "wc"
            | "date"
            | "uname"
            | "df"
            | "du"
            | "stat"
            | "env"
            | "git"
    ) {
        if bin == "git" {
            if parts.len() > 1 && matches!(parts[1], "status" | "log" | "diff" | "branch" | "show") {
                return RiskLevel::Safe;
            }
            return RiskLevel::Warn;
        }
        return RiskLevel::Safe;
    }

    // Safe builds or checks
    if matches!(bin, "cargo" | "python" | "python3" | "node" | "npm" | "pytest" | "ruff") {
        if lower.contains("install") || lower.contains("publish") {
            return RiskLevel::Critical;
        }
        return RiskLevel::Warn;
    }

    RiskLevel::Warn
}

/// Execute sandboxed shell command
pub fn run_sandboxed_command(
    cmd: &str,
    cwd: Option<&Path>,
    timeout_ms: u64,
    root_password: Option<&str>,
) -> CommandOutput {
    let start_time = Instant::now();
    let risk_level = classify_command_risk(cmd);

    let (mut child_cmd, stdin_payload) = if let Some(pass) = root_password {
        // If sudo command with root password provided
        if cmd.trim().starts_with("sudo ") {
            let mut c = Command::new("sudo");
            c.arg("-S"); // read password from standard input
            for part in cmd.trim().strip_prefix("sudo ").unwrap_or(cmd).split_whitespace() {
                c.arg(part);
            }
            (c, Some(format!("{}\n", pass)))
        } else {
            let mut c = Command::new("bash");
            c.args(["-c", cmd]);
            (c, None)
        }
    } else {
        let mut c = Command::new("bash");
        c.args(["-c", cmd]);
        (c, None)
    };

    if let Some(dir) = cwd {
        child_cmd.current_dir(dir);
    }

    child_cmd.stdin(if stdin_payload.is_some() { Stdio::piped() } else { Stdio::null() });
    child_cmd.stdout(Stdio::piped());
    child_cmd.stderr(Stdio::piped());

    let mut child = match child_cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return CommandOutput {
                exit_code: -1,
                stdout: String::new(),
                stderr: format!("Failed to spawn process: {}", e),
                duration_ms: start_time.elapsed().as_millis() as u64,
                timed_out: false,
                risk_level,
            };
        }
    };

    if let (Some(payload), Some(mut stdin)) = (stdin_payload, child.stdin.take()) {
        let _ = stdin.write_all(payload.as_bytes());
    }

    // Wait or poll with timeout
    let timeout_duration = std::time::Duration::from_millis(timeout_ms);
    let mut timed_out = false;

    let poll_interval = std::time::Duration::from_millis(25);
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => break,
            Ok(None) => {
                if start_time.elapsed() >= timeout_duration {
                    let _ = child.kill();
                    timed_out = true;
                    break;
                }
                std::thread::sleep(poll_interval);
            }
            Err(_) => {
                break;
            }
        }
    }

    let output = child.wait_with_output();
    let duration_ms = start_time.elapsed().as_millis() as u64;

    match output {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);

            // Cap output to 500KB to prevent memory blowing up
            let capped_stdout = if stdout.len() > 500_000 {
                format!("{}... [output truncated at 500KB]", &stdout[..500_000])
            } else {
                stdout.to_string()
            };

            let capped_stderr = if stderr.len() > 100_000 {
                format!("{}... [stderr truncated at 100KB]", &stderr[..100_000])
            } else {
                stderr.to_string()
            };

            CommandOutput {
                exit_code: out.status.code().unwrap_or(-1),
                stdout: capped_stdout,
                stderr: capped_stderr,
                duration_ms,
                timed_out,
                risk_level,
            }
        }
        Err(e) => CommandOutput {
            exit_code: -1,
            stdout: String::new(),
            stderr: format!("Error reading command output: {}", e),
            duration_ms,
            timed_out,
            risk_level,
        },
    }
}
