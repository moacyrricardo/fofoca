@AGENTS.md

## Spec workflow

Tracker:       none — `specs/` and `specs/CATALOG.md` are the tracker (no Linear, no GitHub
               Projects); specs carry no `Issue:` header
Branch prefix: spec-only PR `moacyrricardo/spec-NNN-slug`; build on
               `moacyrricardo/spec-NNN-slug-build`, stacked on the spec PR
Start a build: no issue step and no `Linear:` header. Create `…-slug-build` from the spec branch;
               its FIRST commit is the `todo → doing` rename (`spec-NNN Start build (todo→doing)`)
               with the header `Status: doing` / `Branch: <build branch>`. The rename never goes
               to `main` and is never pushed to `main`; the build PR's base is the spec branch.
               (spec-workflow 0.2.2's `start` still assumes Linear and a push to `main`: don't
               run it here until a plugin version honours `Tracker: none`.)
Specs dir:     specs/
Commit/PR division: AGENTS.md "Specs and process" (there is no CONTRIBUTING.md)
API Modules:   none (`fofoca-core` is only consumed inside this workspace)
Version-bump policy: AGENTS.md "Versions and releases" — only a release PR bumps, all three
               version files together; spec and fix PRs never bump.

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
