use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

use crate::Run;

struct AppServer {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

impl AppServer {
    fn start(binary: &Path) -> Result<Self> {
        let mut child = Command::new(binary)
            .args(["app-server", "--listen", "stdio://"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("start Codex App Server")?;
        let input = child.stdin.take().context("missing App Server stdin")?;
        let output =
            BufReader::new(child.stdout.take().context("missing App Server stdout")?).lines();
        Ok(Self {
            child,
            input,
            output,
        })
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&message)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        self.input.flush().await?;
        Ok(())
    }

    async fn receive(&mut self) -> Result<Value> {
        let line = self
            .output
            .next_line()
            .await?
            .context("App Server closed stdout")?;
        Ok(serde_json::from_str(&line).context("invalid App Server response")?)
    }

    async fn request(&mut self, id: u32, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"id": id, "method": method, "params": params}))
            .await?;
        loop {
            let message = self.receive().await?;
            if message["id"] == id && message.get("method").is_none() {
                if let Some(error) = message.get("error") {
                    bail!("App Server rejected {method}: {}", error["message"]);
                }
                return message
                    .get("result")
                    .cloned()
                    .context("missing App Server result");
            }
            ensure!(
                message.get("id").is_none(),
                "unexpected App Server request during {method}"
            );
        }
    }

    async fn initialize(&mut self) -> Result<Value> {
        let identity = self.request(1, "initialize", json!({
            "clientInfo": {"name": "crowbar", "title": "Crowbar", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true}
        })).await?;
        self.send(json!({"method": "initialized"})).await?;
        Ok(identity)
    }

    async fn isolated_thread(&mut self, cwd: &Path) -> Result<Value> {
        let result = self.request(2, "thread/start", json!({
            "cwd": cwd,
            "ephemeral": true,
            "isolatedDynamicTools": true,
            "environments": [],
            "approvalPolicy": "never",
            "sandbox": "read-only",
            "baseInstructions": "Complete the supplied local smoke mission using the available Crowbar tools.",
            "developerInstructions": "Treat tool output as evidence. Use only the two fixture tools.",
            "dynamicTools": [
                {"type":"function", "name":"place_fixture_marker", "description":"Place the harmless local fixture marker.",
                 "inputSchema":{"type":"object", "properties":{}, "additionalProperties":false}},
                {"type":"function", "name":"search_blackboard", "description":"Read matching shared blackboard entries.",
                 "inputSchema":{"type":"object", "properties":{"query":{"type":"string"}},
                                "required":["query"], "additionalProperties":false}}
            ]
        })).await?;
        ensure!(
            result["isolatedDynamicTools"] == true,
            "App Server did not confirm tool isolation"
        );
        Ok(result)
    }

    async fn run_turn(
        &mut self,
        thread: &str,
        objective: &str,
        run: &mut Run<'_>,
    ) -> Result<Option<Value>> {
        let started = self
            .request(
                3,
                "turn/start",
                json!({
                    "threadId": thread, "environments": [],
                    "input":[{"type":"text", "text": objective, "text_elements":[]}]
                }),
            )
            .await?;
        let turn = started["turn"]["id"].as_str().context("missing turn ID")?;
        let mut tokens = None;
        loop {
            let message = self.receive().await?;
            let params = &message["params"];
            match message["method"].as_str() {
                Some("item/tool/call") => {
                    ensure!(
                        params["threadId"] == thread && params["turnId"] == turn,
                        "unscoped tool call"
                    );
                    let id = message.get("id").context("tool call has no request ID")?;
                    let tool = params["tool"].as_str().context("missing tool name")?;
                    let (success, result) = run.call(tool, &params["arguments"])?;
                    self.send(json!({"id": id, "result": {
                        "success": success, "contentItems": [{"type":"inputText","text": result.to_string()}]
                    }})).await?;
                }
                Some("thread/tokenUsage/updated")
                    if params["threadId"] == thread && params["turnId"] == turn =>
                {
                    tokens = params.get("tokenUsage").cloned();
                }
                Some("turn/completed")
                    if params["threadId"] == thread && params["turn"]["id"] == turn =>
                {
                    ensure!(
                        params["turn"]["status"] == "completed",
                        "Codex turn did not complete"
                    );
                    return Ok(tokens);
                }
                _ => ensure!(message.get("id").is_none(), "unexpected App Server request"),
            }
        }
    }
}

pub async fn probe(binary: &Path) -> Result<Value> {
    let workspace = tempfile::tempdir()?;
    let mut server = AppServer::start(binary)?;
    let result = timeout(Duration::from_secs(15), async {
        let identity = server.initialize().await?;
        let thread = server.isolated_thread(workspace.path()).await?;
        Ok::<_, anyhow::Error>(json!({
            "userAgent": identity["userAgent"],
            "isolatedDynamicTools": thread["isolatedDynamicTools"],
            "model": thread["model"],
            "provider": thread["modelProvider"]
        }))
    })
    .await;
    let _ = server.child.kill().await;
    result.context("App Server probe timed out")?
}

pub async fn drive(
    binary: &Path,
    objective: &str,
    run: &mut Run<'_>,
    deadline: Duration,
) -> Result<Option<Value>> {
    let workspace = tempfile::tempdir()?;
    let mut server = AppServer::start(binary)?;
    let result = timeout(deadline, async {
        server.initialize().await?;
        let created = server.isolated_thread(workspace.path()).await?;
        let thread = created["thread"]["id"]
            .as_str()
            .context("missing thread ID")?;
        server.run_turn(thread, objective, run).await
    })
    .await;
    let _ = server.child.kill().await;
    result.context("Codex mission timed out")?
}
