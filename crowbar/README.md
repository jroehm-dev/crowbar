# Crowbar

Crowbar's first fixture exercises the mission loop on a private local run directory. It dispatches a tool that creates a harmless marker, reads the resulting blackboard entry, verifies the file independently, and saves the ledger and run result.

From the repository root, run:

```sh
cargo run --locked --manifest-path crowbar/Cargo.toml -- run \
  --mission crowbar/examples/marker.json --store ontology --run-dir crowbar/runs
```

Choose `transcript`, `glossary`, `dictionary`, or `ontology` with `--store`. The smoke fixture renders the same observation through each store. Each run gets its own `run.sqlite`, `results.json`, `attack-path.json`, and evidence directory. The SQLite ledger stores action dispatch and outcome separately, so an interrupted action can be identified by a missing outcome.

The default fixture driver is deterministic and performs no inference. Use `probe` to check whether a Codex executable supports the isolated App Server thread required by Crowbar. Use `--driver codex` with `run` to let a compatible App Server drive the same fixture. Both commands accept `--codex-bin` for the upstream or fork-built binary to test. The Codex driver uses the selected binary's configured provider and only accepts the fixture's two tools from the verified thread and turn.

This crate is the first vertical slice. The smoke ontology uses local observation and action types. Importing the pinned Method schema, expanding relationship-aware retrieval, implementing lab adapters, and running the multi-leg benchmark are later milestones.
