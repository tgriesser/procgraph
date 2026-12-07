# procgraph

[![CI](https://github.com/tgriesser/procgraph/actions/workflows/ci.yml/badge.svg)](https://github.com/tgriesser/procgraph/actions/workflows/ci.yml)
[![codecov](https://codecov.io/gh/tgriesser/procgraph/graph/badge.svg)](https://codecov.io/gh/tgriesser/procgraph)
[![npm](https://img.shields.io/npm/v/procgraph)](https://www.npmjs.com/package/procgraph)
[![crates.io](https://img.shields.io/crates/v/procgraph)](https://crates.io/crates/procgraph)

Run a **dependency graph of processes** from one YAML file. procgraph handles three kinds of task:

- **Long-lived services**: dev servers and watch-mode compilers.
- **One-shot tasks**: clean, migrate, codegen.
- **File-triggered tasks**: tasks that re-run or restart when files change.

Each task starts as soon as the tasks it depends on are ready. The dashboard shows every task's
state and output, and lets you stop or restart any one of them. It comes as a terminal UI and
as a web page.

It replaces hand-ordered `gulp.series(...)`/`gulp.parallel(...)` pipelines and ad-hoc spawn
helpers. You declare what each task needs, and procgraph works out the order.

```
 procgraph  dev  9/12 ok                     ✓ App ready at http://localhost:3000  http://127.0.0.1:4545
 ✓ clean            6ms    │ api ready · pid 83786 · run 2
 ✓ docs            10ms    │ $ echo "booting api with $(ls "$OUT_DIR/api" | wc -l) module(s)" … (+3 lines)
 ● compile:core   41.2s    │ booting api with 1 module(s)
 ● compile:api    12.0s    │ listening on :3000
 ● compile:web    41.2s    │ ✓ ready in 1.0s
 ✓ migrate        630ms    │ GET /health 200 16:33:59
 · reset-db          idle  │ change detected: .out/api/index.js; restarting
 ● api            10.9s    │
 ● web            39.6s    │
 ↻ worker          1.2s ↻3 │
 – cdn-upload     skipped  │
 ↑↓ select  a all logs  / search  r restart  R restart +deps  s stop/start  i info  d graph  ? help  q quit
```

## Installing

procgraph runs on macOS and Linux (x64 and arm64).

```sh
npm install --save-dev procgraph    # or pnpm / yarn / bun; then `npx procgraph`
cargo binstall procgraph            # prebuilt binary via cargo-binstall
cargo install procgraph             # build from source
```

Prebuilt tarballs for every platform are attached to each
[GitHub release](https://github.com/tgriesser/procgraph/releases).

## Building

You need a Rust toolchain (1.95 or newer; edition 2024). If `cargo` isn't found after installing
with rustup, add `~/.cargo/bin` to your `PATH`.

```sh
# Debug build: ./target/debug/procgraph
cargo build

# Optimized build: ./target/release/procgraph
cargo build --release

# Install onto your PATH (~/.cargo/bin/procgraph)
cargo install --path .

# Run without installing (everything after -- goes to procgraph)
cargo run -- -c examples/demo/procgraph.yaml list
```

## Trying the demo

`examples/demo/` is a small, self-contained project that only needs `sh`. Every feature appears
in it at least once.

```sh
cd examples/demo

procgraph run                      # pick a target, group or task, then run it in the TUI
procgraph run dev                  # skip the picker: run the `dev` target
procgraph run --web                # ...and the dashboard at http://127.0.0.1:4545
procgraph run --ui web             # dashboard plus plain output, no TUI
procgraph run build --ui plain     # a one-shot target: exits 0/1 when finished, good for CI
procgraph run --profile test       # same graph with the test profile's env
procgraph run --set CDN_URL=https://cdn.example   # enables the `cdn-upload` task
procgraph run api                  # just `api` and everything it depends on
procgraph run compile              # a whole matrix group
```

While it runs:

- Edit `src/api/index.js`. `compile:api` rebuilds, and its new output restarts `api`.
- Edit `docs/intro.md`. `docs` re-runs.
- Watch `worker` crash and restart with an increasing backoff.
- On a fresh checkout, `migrate` fails, runs `reset-db`, and then succeeds on retry.

To inspect a config without running it:

```sh
procgraph list                 # targets, tasks, profiles
procgraph graph dev            # layered dependency graph
procgraph graph dev --dot | dot -Tsvg > graph.svg
procgraph validate             # checks every target and profile
```

`examples/webapp.yaml` is a larger reference config: compilers, migrations, a bundler, API
servers, codegen watchers, and test/e2e profiles. It isn't runnable on its own, but you can
read it or run `procgraph -c examples/webapp.yaml graph e2e`.

## CLI

```
procgraph [-c FILE] run [NAMES...] [--profile P] [--set K=V]... [--ui auto|tui|plain|web] [--web] [--port N] [--no-launch]
procgraph [-c FILE] graph [NAMES...] [--profile P] [--set K=V]... [--dot]
procgraph [-c FILE] list
procgraph [-c FILE] validate
procgraph [-c FILE] edit [--port N] [--no-launch]
```

- `NAMES` can be targets, tasks, or matrix groups. With no names on a terminal, `run` lists them
  all to pick from: ↑/↓ to move, type to filter, Enter to run, Esc to cancel. The `default`
  target, if there is one, starts highlighted. When stdin or stdout isn't a terminal, or `$CI` is
  set, it runs the `default` target instead.
- Without `-c`, procgraph uses the nearest `procgraph.yaml` (or `.yml`) in the current directory
  or a parent. `$PROCGRAPH_CONFIG` also works.
- `--ui auto` (the default) picks the TUI on a terminal and plain output when piped or when `$CI` is set.
- `--web` adds the dashboard and opens it in your browser (`--no-launch` skips that, and so does
  having `$CI` set). Without `--web`, press `w` in the TUI to start and open it later, or to reopen
  a closed tab. If the default port is taken, a free one is used; an explicit `--port` is used as
  given. The dashboard only listens on 127.0.0.1.
- `edit` opens the config editor in your browser without running anything. If there's no config
  yet, it starts from a template and creates `procgraph.yaml` (or the `-c` path) on first save.
- Exit codes: `0` on success or when you quit, `1` when a one-shot run finished with failures,
  `2` on a config error.

## Configuration

```yaml
version: 1

settings:
  shell: [sh, -c]        # how `cmd` is run (e.g. [bash, -lc])
  force_color: true      # sets FORCE_COLOR/CLICOLOR_FORCE for children (output is piped)
  stop_timeout: 5s       # SIGTERM → SIGKILL grace period
  port: 4545             # dashboard port

env_file: [.env, { path: .env.local, required: false }]
env:
  NODE_ENV: development
  BUILD_DIR: .build
  PATH: ./node_modules/.bin:${PATH}

profiles:
  test:
    env_file: .env.test
    env: { NODE_ENV: test, BUILD_DIR: .build-test }

tasks:
  compile:
    matrix: { pkg: [server, api] }       # expands to compile:server, compile:api
    name: compile:${pkg}                  # optional; the default is <task>:<values>
    kind: service
    cmd: tsc -p ${pkg} --watch
    ready_on: "Found 0 errors"
    depends_on: clean

  server:
    kind: service
    cmd: node $BUILD_DIR/server/index.js
    depends_on: [compile, migrate]        # `compile` = every instance of the group
    ready_on: listening on
    restart: on-failure
    watch: { paths: "$BUILD_DIR/server/**", debounce: 300ms }

targets:
  default: [dev]
  dev:
    tasks: [server, web]
    ready_message: Open http://localhost:3000
  test:
    profile: test
    tasks: [server]
```

### Tasks

| field | meaning |
| --- | --- |
| `cmd` | Shell command, run with `settings.shell` in its own process group. Its stdin is open but never written to (some watchers, like `esbuild --watch`, stop when stdin closes). |
| `kind` | `oneshot` (default) runs to completion. `service` is long-lived; one that exits before it's ready fails, whatever its exit code. |
| `depends_on` | Task names or matrix group names (one or a list). |
| `ready_on` | Regex matched against each output line with ANSI stripped. The task counts as satisfied once it matches. A service without `ready_on` is satisfied as soon as it starts. |
| `ready_when` | A check procgraph polls: `{ tcp: 3306 }` (or `host:port`), `{ http: "http://localhost:9100/health" }` (2xx/3xx), or `{ cmd: "mysqladmin ping" }` (exit 0), plus an optional `interval` (default 500ms). A service is ready once this passes (and `ready_on` matches, if set). A oneshot is done once it exits 0 *and* this passes. A task with `ready_when` and no `cmd` just waits, e.g. for a database started elsewhere. |
| `fail_on` | Regex. A matching line fails the task and stops it. |
| `ready_timeout` | Fail if the task isn't ready in this long (`500ms`, `5s`, `2m`): `ready_on` hasn't matched or `ready_when` hasn't passed. |
| `restart` | For services: `never` (default), `on-failure`, or `always`. Backoff starts at 500ms, doubles up to 10s, and resets once the service has stayed up for 10s. |
| `watch` | Globs (one, a list, or `{ paths, ignore, debounce }`). A change restarts a running task, or re-runs a finished one. Debounce defaults to 300ms. Changes to files that are older than the task's current run are ignored, since the run already saw them (the OS can report writes late, e.g. a dependency's build output). |
| `retry` | For oneshots: `{ attempts: 1, before: other-task, delay: 500ms }`. `before` must succeed before each retry. |
| `when` | All conditions must hold, otherwise the task is **skipped**, and skipped tasks count as satisfied. Conditions: `env_set`, `env_unset`, `env: {K: V}`, `file_exists`, `profile`. |
| `matrix` | Expands the task once per combination of values. |
| `cwd`, `env`, `env_file` | Per-task working directory and environment. |
| `stop_timeout` | Per-task override of `settings.stop_timeout`. |
| `tty` | `true` runs the command in a pseudo-terminal, for programs that act differently without one (an interactive login step that only runs when `stdin` is a TTY, progress output). stdout and stderr arrive as one stream. |
| `description` | Shown in `list`, the TUI and the dashboard. |

### Targets

A target names the root tasks to run. Their dependencies are pulled in automatically. Targets
can also list other targets, which is how variants work:

```yaml
targets:
  dev:      { tasks: [server, web], ready_message: Ready! }
  dev:e2e:  { profile: e2e, tasks: [dev, wait-for-indexer] }
```

A task with `when: { profile: e2e }` is skipped in `dev` and runs in `dev:e2e`. Tasks that
depend on it don't need to know which variant is running.

A short list (`build: [bundle, migrate]`) also works. `description`, `profile`, `env`,
`env_file` and `ready_message` are optional.

### Variables and paths

- Env is layered in this order, with later layers winning:
  1. procgraph's own environment
  2. top-level `env_file`, then `env`
  3. the profile's `env_file`, then `env`
  4. the targets' `env_file`, then `env`
  5. `--set` overrides
  6. the task's `env_file`, then `env`
- Every config-defined variable is exported to the task.
- In `env` values, `cwd`, `watch`, `env_file`, `when` and `ready_message`, procgraph expands
  `$VAR`, `${VAR}`, `${VAR:-default}`, `${VAR:?error message}`, and `$$` (a literal `$`).
- In `cmd`, procgraph only substitutes matrix variables (`${pkg}`). Everything else is left for
  the shell. That's safe because every config variable is exported, and it means shell code
  like `for f in *; do echo "$f"; done` works unchanged.
- `cwd` and `env_file` are relative to the config file. `watch` and `file_exists` are relative to
  the task's `cwd`.

### Task states

```
idle → waiting → running → ready / done
                    ↘ failed → (dependents) blocked
         restarting ↺   stopping → stopped      skipped
```

- *Satisfied* means `ready`, `done` or `skipped`. A task starts once all its dependencies are satisfied.
- A failed or stopped dependency blocks its dependents. Restarting the dependency unblocks them.
- `idle` tasks are in the plan but only run when needed. Examples: a `retry.before` task, or a
  task you start by hand.
- A run is **ready** once every root task is satisfied. At that point procgraph shows the
  `ready_message`.
- A run is **finished** when nothing is left running and nothing is being watched.

### Shutdown

Ctrl-C, `q`, **Stop all** in the dashboard, and SIGTERM all shut down the same way:

1. procgraph stops dependents before the tasks they depend on.
2. Each process group gets SIGTERM, then SIGKILL after `stop_timeout`.
3. Grandchildren that outlive their parent are cleaned up too.
4. A second Ctrl-C/`q` kills everything immediately.

## Interfaces

**TUI keys:**

| keys | action |
| --- | --- |
| `↑↓` / `j k` | Select a task. |
| `a` / `tab` | Interleaved logs of all tasks. |
| `/` | Filter log lines (`esc` clears the filter). |
| `PgUp` `PgDn` `^u` `^d` `Home` `End` / `f` | Scroll, or follow new output. |
| `r` | Restart the task. |
| `R` | Restart the task and everything that depends on it. |
| `s` | Stop or start the task. |
| `c` | Clear the visible logs. |
| `i` / `enter` | Task details: command, env, dependencies, watch globs, and CPU/memory sparklines. |
| `d` | Dependency graph. |
| `w` | Open the web dashboard in a browser. Starts it first if the run didn't use `--web`. |
| `^r` | Reload the config file and apply the changes to this run. |
| `?` | Help. |
| `q` | Quit. |

**Dashboard** (`--web`) has:

- A task list grouped by layer, in a sidebar you can resize by dragging its edge (double-click
  resets it). Under each task, links to the TCP ports its processes are listening on.
- Debugger ports (`node --inspect`, Chrome's `--remote-debugging-port`) are marked **debug**.
  Clicking one opens Chrome's hosted DevTools attached to the process; Chrome asks once to let
  that page reach your local network. Pages can't open `devtools://` links, so **⧉** copies the
  built-in DevTools link instead, for pasting into the address bar.
- Live logs with ANSI colors, search, and follow mode.
- Restart, restart with dependents, and stop/start buttons.
- A details tab (resolved command, env, dependencies, watch globs).
- A graph tab that draws the DAG colored by state.
- A resources tab that charts CPU and memory over the last 10 minutes: every task under
  **All output**, or just the selected task. All output can be **Stacked** (each task is a band,
  so the top edge is the total) or drawn as **Lines** with a dashed total.

Keys: `j/k` select, `a` all output, `/` search, `r` restart, `1/2/3/4` switch tabs.

**Resource usage** is sampled once a second for each task's whole process tree: the task's
process plus everything it started, found by following parent pids. CPU is a percentage of
one core, so a task that keeps two cores busy shows 200%, and all tasks together can reach
100% × the number of cores (shown next to the totals). It's measured from each process's
cumulative CPU time over the wall time between samples. Memory is resident memory (RSS).
The TUI shows both next to each task, with totals in the header. Sampling starts when a UI
first asks for it: right away in the TUI, and when the dashboard is first opened otherwise.
A process that daemonizes (detaches and is reparented to init) is no longer counted.

**Config editor** (`procgraph edit`, or **Edit config** in the dashboard) edits the YAML file:

- Forms for settings, profiles, tasks and targets, with a YAML tab that stays in sync. Form edits
  change only the lines they touch, so comments, key order and formatting are kept.
- Renaming a task, target or profile updates every reference to it, including matrix instance
  names like `compile:api`. Deleting one lists the references it will remove.
- Every change is checked with the same rules as `procgraph validate`. Problems are listed with
  their line, and the field they belong to is marked in the form. A graph preview shows what
  any target and profile would run.
- **Save** writes the file in one step, via a temp file and rename. If the file changed on disk
  since it was loaded, you're asked whether to load it or overwrite it.
- During `procgraph run --web`, **Save & apply** (`⌘⇧S`) also reloads the running config.

**Reloading** (Save & apply, `^r` in the TUI, or `POST /api/reload`) re-reads the file and resolves
it with the run's original targets, profile and `--set` values. Tasks are matched by name:

- Unchanged tasks keep running, with their logs.
- Changed tasks restart, or re-run if they had finished. Tasks you stopped stay stopped.
  Changing only a `description` doesn't count as a change.
- New tasks start, and removed tasks are stopped.

Dependents of a changed task aren't restarted; use `R` for that.

The web server only answers requests addressed to `127.0.0.1` or `localhost`, and rejects changes
coming from other sites. That keeps a web page you visit from stopping your tasks or saving a
config that runs commands.

Every request also needs the run's access token, so other users and programs on the machine
can't use the dashboard either. The link procgraph prints (and opens) ends in `?token=…`; opening
it stores the token in a cookie for that port and drops it from the URL. Each run makes a new
token. Scripts send it as `Authorization: Bearer <token>`.

**HTTP API**, used by the dashboard and usable from scripts (with the token):

```
GET  /api/state                    plan + statuses + run status
GET  /api/logs?tail=N              interleaved logs
GET  /api/tasks/{id}/logs?tail=N
GET  /api/metrics                  CPU/memory history: {interval_ms, capacity, times,
                                   tasks: {name: [{cpu, rss} | null, ...]}}
POST /api/tasks/{id}/{start|stop|restart|restart-tree|clear-logs}
POST /api/shutdown
POST /api/reload                   re-read the config file and apply it
GET  /api/events                   WebSocket: snapshot, then task/log/run/plan/metrics events;
                                   also accepts {"action":"restart","task":3}
GET  /api/config                   {path, exists, text, version, live, selection, profile}
POST /api/config/validate          {text, target?, profile?} -> {ok, errors, plan, ...}
PUT  /api/config                   {text, base_version, apply?, force?}; 409 if the file
                                   changed, 422 if invalid (unless force)
```

A `plan` event means the config was reloaded and task ids may have changed; fetch `/api/state`
again.

## Coming from gulp

| gulp | procgraph |
| --- | --- |
| `gulp.series(a, b)` where `b` needs `a` | `b: { depends_on: a }` |
| `gulp.parallel(a, b)` | Nothing to write: tasks without a dependency between them run concurrently. |
| `series(watchCompile, server)` that resolves on a "compiled" line | `compile: { kind: service, ready_on: compiled }` and `server: { depends_on: compile }` |
| `respawnOnCrash` | `restart: on-failure` |
| nodemon / node-dev restarting on build output | `watch:` on the task |
| `setTestEnv()` mutating `process.env` | `profiles.test.env` plus `profile: test` on a target |
| `if (process.env.X) ... else return` | `when: { env_set: X }` |
| try/catch → reload DB → retry migrations | `retry: { before: reset-db }` |
| a loop that defines N similar tasks | `matrix:` |
| `--flags` read from argv | `--set FLAG=1`, read as `$FLAG` / `when: { env: { FLAG: "1" } }` |
| `dev` vs `dev:e2e` variants built in code | A target that lists another target, plus `when: { profile }` |
| typing an app's name on stdin to restart it | `r` in the TUI, or the Restart button |
| `killall node` when shutdown hangs | Process groups and SIGKILL escalation, built in. |

## Development

```sh
cargo test                                  # unit + integration tests (engine, plan, TUI, web)
node --test tests/js/*.test.mjs             # the editor's YAML editing (node 22+)
cargo clippy --all-targets -- -D warnings
cargo fmt
```

Layout:

| path | contents |
| --- | --- |
| `src/config.rs` | YAML schema (serde) |
| `src/plan.rs` | Selection, env layering, matrix expansion, validation → `Plan` |
| `src/graph.rs` | Closure, cycle detection, layering |
| `src/engine.rs` | Supervisor: task state machine, spawning, signals, restarts, retries |
| `src/watch.rs` | Debounced glob watching (notify + globset) |
| `src/ports.rs` | Listening ports per process group (via `lsof`), debugger detection and DevTools links |
| `src/logs.rs` | Bounded per-task and interleaved log buffers |
| `src/ui/tui/` | ratatui app (`app.rs` state/keys, `view.rs` drawing) |
| `src/validate.rs` | Whole-config checks shared by `validate` and the editor |
| `src/reload.rs` | Re-resolving a run's config for hot reload |
| `src/ui/web/` | axum REST + WebSocket server, config API, and the embedded dashboard and editor |
| `src/ui/web/assets/config-doc.js` | Comment-preserving YAML edits, renames and reference updates |
| `src/ui/web/assets/vendor/yaml.mjs` | [yaml](https://github.com/eemeli/yaml) 2.9.1 (ISC), bundled into one file |
| `src/ui/plain.rs` | Prefixed line output |

The UIs talk to the engine only through `Command`s (start/stop/restart/shutdown), a broadcast
stream of `Event`s, and a shared snapshot. Any number of front ends can attach to one run.

Platform: macOS and Linux (it uses Unix process groups and signals). Showing listening ports
needs `lsof`; without it, ports just aren't shown.

### Releasing

`Cargo.toml`'s `version` is the only version number. To release:

1. Run **Prepare release** from the Actions tab (or `gh workflow run prepare-release.yml -f
   bump=minor`). It opens a `Release vX.Y.Z` pull request that bumps `Cargo.toml` and
   `Cargo.lock`, and starts CI and a release dry run on it.
2. Merge the pull request.

Merging runs the [Release workflow](.github/workflows/release.yml): it builds a static binary for
each platform, publishes `procgraph` and its `@procgraph/<os>-<cpu>` binary packages to npm and
the crate to crates.io, then tags the merge commit `vX.Y.Z` and creates a GitHub release with the
binaries attached. If a step fails, re-run the workflow; whatever already went out is skipped. The
`pre*` bumps make versions like `0.2.0-beta.0`, which become a GitHub prerelease and npm's `next`
tag. Pull requests that change `Cargo.toml`, `Cargo.lock` or `npm/` get a dry run of the whole
release, as does running the Release workflow by hand.

The npm side lives in `npm/`: `procgraph/` is the package users install (a small launcher that
runs the binary from the matching platform package), `stage.mjs` builds all five packages from
the release tarballs, and `publish.mjs` publishes them, skipping versions that already exist.

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
