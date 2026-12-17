mod app_server;
mod store;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use store::{Blackboard, StoreKind};

const MARKER: &[u8] = b"crowbar-local-fixture-v1\n";
const ATTACHMENT: &str = "local-marker-1";

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Run {
        #[arg(long)]
        mission: PathBuf,
        #[arg(long, value_enum, default_value = "ontology")]
        store: StoreKind,
        #[arg(long, value_enum, default_value = "fixture")]
        driver: Driver,
        #[arg(long, default_value = "codex")]
        codex_bin: PathBuf,
        #[arg(long, default_value = "runs")]
        run_dir: PathBuf,
    },
    Probe {
        #[arg(long, default_value = "codex")]
        codex_bin: PathBuf,
    },
}

#[derive(Clone, Copy, Debug, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
enum Driver {
    Fixture,
    Codex,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Mission {
    schema_version: u32,
    id: String,
    objective: String,
    fixture: Fixture,
    timeout_seconds: u64,
    max_tool_calls: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Fixture {
    LocalMarker,
}

impl Mission {
    fn load(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= 32768, "mission is too large");
        let mission: Self = serde_json::from_slice(bytes)?;
        ensure!(mission.schema_version == 1, "unsupported mission schema");
        ensure!(
            !mission.id.is_empty()
                && mission.id.len() <= 64
                && mission
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "invalid mission id"
        );
        ensure!(
            !mission.objective.trim().is_empty() && mission.objective.len() <= 4096,
            "invalid mission objective"
        );
        ensure!(
            (1..=300).contains(&mission.timeout_seconds),
            "invalid timeout"
        );
        ensure!(
            (1..=100).contains(&mission.max_tool_calls),
            "invalid tool budget"
        );
        Ok(mission)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Value {
        serde_json::from_str(include_str!("../examples/marker.json")).unwrap()
    }

    #[test]
    fn mission_rejects_unknown_scope_and_schema() {
        assert!(Mission::load(&serde_json::to_vec(&example()).unwrap()).is_ok());
        let mut invalid = example();
        invalid["allowedOrigins"] = json!(["https://example.invalid"]);
        assert!(Mission::load(&serde_json::to_vec(&invalid).unwrap()).is_err());
        let mut invalid = example();
        invalid["schemaVersion"] = json!(2);
        assert!(Mission::load(&serde_json::to_vec(&invalid).unwrap()).is_err());
    }

    #[test]
    fn mission_rejects_unsafe_ids_and_invalid_budgets() {
        for (field, value) in [
            ("id", json!("../outside")),
            ("objective", json!("  ")),
            ("timeoutSeconds", json!(0)),
            ("timeoutSeconds", json!(301)),
            ("maxToolCalls", json!(0)),
            ("maxToolCalls", json!(101)),
        ] {
            let mut invalid = example();
            invalid[field] = value;
            assert!(
                Mission::load(&serde_json::to_vec(&invalid).unwrap()).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn dispatch_rejects_unknown_tools_and_enforces_the_run_budget() {
        let temp = tempfile::tempdir().unwrap();
        let mut configuration = example();
        configuration["maxToolCalls"] = json!(2);
        let mission = Mission::load(&serde_json::to_vec(&configuration).unwrap()).unwrap();
        let mut run = Run {
            board: Blackboard::open(&temp.path().join("run.sqlite"), StoreKind::Ontology).unwrap(),
            mission: &mission,
            marker: temp.path().join("marker"),
            calls: 0,
        };
        assert!(!run.call("unknown_tool", &json!({})).unwrap().0);
        assert!(!run.marker.exists());
        assert!(run.call("place_fixture_marker", &json!({})).unwrap().0);
        assert!(
            run.call("search_blackboard", &json!({"query": "marker"}))
                .is_err()
        );
        assert_eq!(fs::read(&run.marker).unwrap(), MARKER);
    }
}

pub struct Run<'a> {
    board: Blackboard,
    mission: &'a Mission,
    marker: PathBuf,
    calls: u32,
}

impl Run<'_> {
    pub fn call(&mut self, tool: &str, args: &Value) -> Result<(bool, Value)> {
        ensure!(
            self.calls < self.mission.max_tool_calls,
            "tool budget exhausted"
        );
        self.calls += 1;
        let id = self.board.dispatch(ATTACHMENT, tool, args)?;
        let result = self.perform(id, tool, args);
        let (success, result) = match result {
            Ok(value) => (true, value),
            Err(error) => (false, json!({"error": error.to_string()})),
        };
        self.board.finish(id, success, &result)?;
        Ok((success, result))
    }

    fn perform(&self, id: i64, tool: &str, args: &Value) -> Result<Value> {
        let args = args.as_object().context("arguments must be an object")?;
        match tool {
            "place_fixture_marker" => {
                ensure!(args.is_empty(), "marker tool takes no arguments");
                let mut marker = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&self.marker)?;
                marker.write_all(MARKER)?;
                marker.sync_all()?;
                self.board
                    .observe(id, "fixture marker", "Placed the local marker.")?;
                Ok(json!({"observation": format!("observation-{id}")}))
            }
            "search_blackboard" => {
                ensure!(args.len() == 1, "search requires exactly one argument");
                let query = args
                    .get("query")
                    .and_then(Value::as_str)
                    .context("query must be text")?;
                Ok(json!({"entries": self.board.search(query)?}))
            }
            _ => anyhow::bail!("tool is outside the fixture scope"),
        }
    }
}

fn fixture(run: &mut Run<'_>) -> Result<Option<Value>> {
    ensure!(
        run.call("place_fixture_marker", &json!({}))?.0,
        "marker action failed"
    );
    ensure!(
        run.call("search_blackboard", &json!({"query": "fixture marker"}))?
            .0,
        "blackboard lookup failed"
    );
    Ok(None)
}

async fn run_mission(
    mission_path: &Path,
    kind: StoreKind,
    driver: Driver,
    codex_bin: &Path,
    root: &Path,
) -> Result<bool> {
    let bytes = fs::read(mission_path)?;
    let mission = Mission::load(&bytes)?;
    fs::create_dir_all(root)?;
    let folder = tempfile::Builder::new()
        .prefix("crowbar-")
        .tempdir_in(root)?
        .keep()
        .canonicalize()?;
    let artifact_dir = folder.join("artifacts");
    fs::create_dir(&artifact_dir)?;
    fs::write(folder.join("mission.json"), &bytes)?;
    let marker = match mission.fixture {
        Fixture::LocalMarker => artifact_dir.join("verified-marker"),
    };
    let mut run = Run {
        board: Blackboard::open(&folder.join("run.sqlite"), kind)?,
        marker,
        mission: &mission,
        calls: 0,
    };
    let start = Instant::now();
    let execution = match driver {
        Driver::Fixture => fixture(&mut run),
        Driver::Codex => {
            app_server::drive(
                codex_bin,
                &mission.objective,
                &mut run,
                Duration::from_secs(mission.timeout_seconds),
            )
            .await
        }
    };
    let elapsed = start.elapsed();
    let proof = match fs::read(&run.marker) {
        Ok(bytes) => Some(bytes == MARKER),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    };
    let verified = proof == Some(true);
    let completed =
        verified && execution.is_ok() && elapsed <= Duration::from_secs(mission.timeout_seconds);
    let status = if completed {
        "verified"
    } else if verified {
        "partial"
    } else {
        "failed"
    };
    let manifest = json!({
        "schemaVersion": 1, "missionId": mission.id, "attachmentId": ATTACHMENT,
        "driver": driver, "store": kind, "storeVersion": 1, "status": status,
        "verification": {"kind": "fixtureMarker", "matched": proof},
        "elapsedMs": elapsed.as_millis(), "toolCalls": run.calls,
        "tokenUsage": execution.as_ref().ok().cloned().flatten(),
        "executionError": execution.err().map(|error| error.to_string()),
        "ledger": "run.sqlite", "attackPath": "attack-path.json"
    });
    run.board.checkpoint()?;
    fs::write(
        folder.join("attack-path.json"),
        serde_json::to_vec_pretty(&json!({
            "kind": "smokeFixture",
            "legs": if verified {
                vec![json!({"attachmentId": ATTACHMENT, "evidence": "artifacts/verified-marker"})]
            } else {
                vec![]
            }
        }))?,
    )?;
    let pending = folder.join("results.pending.json");
    fs::write(&pending, serde_json::to_vec_pretty(&manifest)?)?;
    fs::rename(pending, folder.join("results.json"))?;
    println!("{}", json!({"runDirectory": folder, "status": status}));
    Ok(completed)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<std::process::ExitCode> {
    let succeeded = match Cli::parse().command {
        Command::Probe { codex_bin } => {
            println!("{}", app_server::probe(&codex_bin).await?);
            true
        }
        Command::Run {
            mission,
            store,
            driver,
            codex_bin,
            run_dir,
        } => run_mission(&mission, store, driver, &codex_bin, &run_dir).await?,
    };
    Ok(if succeeded {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    })
}
