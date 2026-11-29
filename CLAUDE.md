@AGENTS.md

## Spec workflow

Tracker:       github
GitHub repo:   moacyrricardo/fofoca   # issues: `gh issue …`
GitHub project: "fo-foca", owned by moacyrricardo   # every spec issue is added to it (`gh project item-add`)
Issue per spec: title `spec-NNN <title>`; the spec's `Issue:` header and CATALOG row hold `#n`;
               the build PR closes it (`Fixes #n`)
Branch prefix: spec-only PR `moacyrricardo/spec-NNN-slug`; build on
               `moacyrricardo/spec-NNN-slug-build` (linked to the issue with
               `gh issue develop <n> --name …`), stacked on the spec PR
Specs dir:     specs/
Commit/PR division: AGENTS.md "Specs and process" (there is no CONTRIBUTING.md)
API Modules:   none (`fofoca-core` is only consumed inside this workspace)
Version-bump policy: none yet — BOL-936. Raise "bump needed?" as a question, not a finding.
               The version lives in `Cargo.toml` `[workspace.package]`, `app/package.json` and
               `app/src-tauri/tauri.conf.json`; a bump changes all three (and the lockfiles).

## Build & test

Toolchain: Rust (workspace `crates/fofoca-core`, `app/src-tauri`), Node + npm, `cargo tauri`.
Run all of these before every commit:

```bash
cargo test -p fofoca-core
cargo clippy --workspace --all-targets        # must be warning-free
cd app && npm run check && npm test && npm run build
```

One module: `cargo test -p fofoca-core <filter>`, or `cd app && npm test` for the UI logic.
Tests needing real models or audio are `#[ignore]` and read their inputs from env vars.

## Dev server

Start: `cd app && npm run build && npx vite preview`  (fake backend, no Tauri)
Port:  4173  (vite preview default)
Ready: `curl -sf http://localhost:4173/` succeeds
Stop:  `kill $(lsof -ti :4173)`
Auth:  none — no dev-login.

## UI evidence

Drive the preview headlessly: the fake backend (`app/src/lib/fake.ts`) serves every screen via hash
routes (`#settings`, `#meeting`, …). The real desktop app (`cargo tauri dev`, vite on 1420) is a
native window the headless agent can't drive, so evidence from the preview must say so (AGENTS.md
"Measure before claiming"). Never capture real meeting data (AGENTS.md "Privacy").
