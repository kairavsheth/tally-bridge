# Tally Bridge

Desktop app for importing bank statement CSVs, classifying transactions, and
creating vouchers in Tally via its local XML API. Built with Tauri 2, Preact,
Rust, and encrypted SQLite. Runs fully offline.

## Workflow

1. Import a bank statement CSV.
2. Review transactions in a fast, keyboard-friendly grid.
3. Fetch companies/ledgers from Tally (local XML API, port 9000).
4. Classify transactions — suggestions come from rules and historic choices,
   always subject to user review unless a rule is marked auto-apply.
5. Generate vouchers and push them to Tally; review results.

## Development

Prerequisites: Node 20+, Rust stable, and the
[Tauri system dependencies](https://v2.tauri.app/start/prerequisites/).

```sh
npm install
npm run tauri dev
```

See `CLAUDE.md` for architecture and conventions.
