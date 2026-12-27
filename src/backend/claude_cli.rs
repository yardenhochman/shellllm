//! Claude Code as a backend: runs the user's own, unmodified `claude` binary,
//! signed in however they signed in. shellllm never sees a credential.
//!
//! Starting `claude` takes about a second, so one process is started ahead of
//! time. Each process answers one request and exits: no request sees another.

use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::{Backend, BackendError, Completion, Prompt, Usage};

/// An unused spare is stopped after this long; the next request starts one.
const SPARE_TTL: Duration = Duration::from_secs(15 * 60);

/// These would switch `claude` from the user's login to API billing, or make it
/// think it runs inside another session.
const DROP_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
];

struct Proc {
    id: u64,
    system: String,
    child: Child,
    stdin: ChildStdin,
    out: Lines<BufReader<ChildStdout>>,
}

pub struct ClaudeCli {
    program: String,
    model: String,
    effort: Option<String>,
    spare: Arc<Mutex<Option<Proc>>>,
    next_id: AtomicU64,
}

fn bad(e: impl std::fmt::Display) -> BackendError {
    BackendError::BadResponse(format!("claude: {e}"))
}

impl ClaudeCli {
    pub fn new(program: String, model: String, effort: Option<String>) -> Self {
        ClaudeCli {
            program,
            model,
            effort,
            spare: Arc::default(),
            next_id: AtomicU64::new(0),
        }
    }

    fn args(&self, system: &str) -> Vec<String> {
        let mut a: Vec<String> = [
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            // No tools, settings, hooks, MCP servers or saved session.
            "--tools",
            "",
            "--setting-sources",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            // An unnamed session costs a second request, to title it.
            "--name",
            "shellllm",
            "--model",
            &self.model,
            "--system-prompt",
            system,
        ]
        .map(String::from)
        .to_vec();
        if let Some(e) = &self.effort {
            a.extend(["--effort".into(), e.clone()]);
        }
        a
    }

    fn start(&self, system: &str) -> std::io::Result<Proc> {
        let mut cmd = Command::new(&self.program);
        cmd.args(self.args(system))
            // Not the user's directory: `claude` reports its cwd to the model.
            .current_dir("/")
            .env("PWD", "/")
            .env_remove("OLDPWD")
            .env("MAX_THINKING_TOKENS", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for k in DROP_ENV {
            cmd.env_remove(k);
        }
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().expect("piped");
        let out = BufReader::new(child.stdout.take().expect("piped")).lines();
        Ok(Proc {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            system: system.into(),
            child,
            stdin,
            out,
        })
    }

    /// Start the process that will answer the next request with this system prompt.
    pub fn prepare(&self, system: &str) {
        let p = match self.start(system) {
            Ok(p) => p,
            Err(e) => return eprintln!("claude-cli: cannot start {}: {e}", self.program),
        };
        let id = p.id;
        *self.spare.lock().unwrap() = Some(p);
        let spare = self.spare.clone();
        tokio::spawn(async move {
            tokio::time::sleep(SPARE_TTL).await;
            let mut s = spare.lock().unwrap();
            if s.as_ref().is_some_and(|p| p.id == id) {
                *s = None;
            }
        });
    }

    /// `prepare`, unless a matching process is already waiting.
    pub fn warm_up(&self, system: &str) {
        let ready = matches!(&*self.spare.lock().unwrap(), Some(p) if p.system == system);
        if !ready {
            self.prepare(system);
        }
    }

    fn take(&self, system: &str) -> Result<Proc, BackendError> {
        if let Some(mut p) = self.spare.lock().unwrap().take()
            && p.system == system
            && matches!(p.child.try_wait(), Ok(None))
        {
            return Ok(p);
        }
        self.start(system)
            .map_err(|e| bad(format!("cannot start {}: {e}", self.program)))
    }
}

impl Backend for ClaudeCli {
    fn name(&self) -> &str {
        &self.model
    }

    fn payload(&self, prompt: &Prompt) -> Value {
        json!({
            "command": self.program,
            "args": self.args(&prompt.system),
            "stdin": prompt.user,
        })
    }

    async fn complete(&self, prompt: &Prompt) -> Result<Completion, BackendError> {
        let start = Instant::now();
        let mut p = self.take(&prompt.system)?;
        let mut msg = json!({
            "type": "user",
            "message": {"role": "user", "content": prompt.user},
        })
        .to_string();
        msg.push('\n');
        p.stdin.write_all(msg.as_bytes()).await.map_err(bad)?;
        while let Some(line) = p.out.next_line().await.map_err(bad)? {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if v["type"] != "result" {
                continue;
            }
            let text = v["result"].as_str().unwrap_or_default().trim().to_string();
            if v["is_error"] == true || v["subtype"] != "success" {
                return Err(bad(if text.is_empty() {
                    v["subtype"].to_string()
                } else {
                    text
                }));
            }
            let n = |k: &str| v["usage"][k].as_u64().unwrap_or(0);
            let done = Completion {
                raw: text,
                usage: Usage {
                    input_tokens: n("input_tokens"),
                    output_tokens: n("output_tokens"),
                    cache_read_tokens: n("cache_read_input_tokens"),
                    cache_write_tokens: n("cache_creation_input_tokens"),
                },
                latency: start.elapsed(),
                needs_escalation: false,
            };
            self.prepare(&prompt.system);
            return Ok(done);
        }
        Err(bad(
            "exited without an answer; is it signed in? (`claude auth login`)",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake(name: &str, body: &str) -> String {
        let p = std::env::temp_dir().join(format!("sl-claude-{name}-{}", std::process::id()));
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.display().to_string()
    }

    fn prompt() -> Prompt {
        Prompt {
            system: "s".into(),
            user: "list files".into(),
        }
    }

    #[tokio::test]
    async fn each_process_answers_once() {
        // Answers with its own pid: a reused process would repeat it.
        let prog = fake(
            "ok",
            r#"read -r line; echo '{"type":"system"}'
echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"echo $$\",\"usage\":{\"input_tokens\":3}}"
read -r line"#,
        );
        let b = ClaudeCli::new(prog.clone(), "m".into(), None);
        let one = b.complete(&prompt()).await.unwrap();
        let spare = b
            .spare
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .child
            .id()
            .unwrap();
        let two = b.complete(&prompt()).await.unwrap();
        assert_eq!(one.usage.input_tokens, 3);
        assert_ne!(one.raw, two.raw);
        assert_eq!(two.raw, format!("echo {spare}"), "the spare was used");
        std::fs::remove_file(prog).ok();
    }

    #[tokio::test]
    async fn failures_are_errors_not_commands() {
        for (name, body, want) in [
            ("exit", "exit 1", "signed in"),
            (
                "limit",
                r#"read -r l; echo '{"type":"result","subtype":"success","is_error":true,"result":"usage limit"}'"#,
                "usage limit",
            ),
        ] {
            let prog = fake(name, body);
            let b = ClaudeCli::new(prog.clone(), "m".into(), None);
            let e = b.complete(&prompt()).await.unwrap_err().to_string();
            // `exit 1` may also lose the race and break the pipe.
            assert!(e.contains(want) || e.contains("pipe"), "{e}");
            std::fs::remove_file(prog).ok();
        }
    }
}
