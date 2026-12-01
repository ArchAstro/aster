# Using Aster

This is a practical Markdown reference for Aster, a dependency-aware task runner
and local-service supervisor for polyglot repositories. It describes commands,
selection syntax, configuration, and output. It does not define policy for a
human or an LLM.

## Mental model

Aster finds the workspace root from the repository's root `aster.toml` or Git
root. It discovers projects from language and build markers such as
`package.json`, `Cargo.toml`, `pyproject.toml`, `go.mod`, `mix.exs`, Gemfiles,
gemspecs, Gradle builds, and Maven POMs. A project address is workspace-relative:

- `//services/api` is a project.
- `//services/api:test` is one target in that project.
- `//self:test` refers to a target in the project containing the current
  `aster.toml`.

Targets such as `deps`, `build`, `test`, `lint`, `format`, `typecheck`, `dev`,
and `clean` come from detected tooling or explicit `aster.toml` configuration.
Aster builds a target graph, runs prerequisites first, parallelizes independent
work, and caches eligible successful results.

## Inspect a workspace before running work

```console
aster list
aster list --json
aster graph
aster graph //services/api:test
aster graph --source                              # what the uncommitted changes reach, down to the tests
aster graph --source --commit origin/main...HEAD  # the same for a branch or range (read as git diff reads it)
aster why //services/api:test //libs/core:build
aster analyze change --base origin/main --head HEAD   # both revisions' definitions and file edges as JSON
```

`list` shows discovered projects, languages, build systems, and targets.
`graph` shows dependencies. `why` explains a dependency path between two target
addresses. `--json` provides structured output where supported.
`analyze change` prints, for two git revisions (or two directories with
`--base-tree` and `--head-tree`), each file's definitions, references and
resolved first-party edges, plus which definitions and edges the change
added, removed or changed (schema `aster-change-v1`; see the README). It only
parses the code and needs no `aster.toml`, so it suits tools that measure an
untrusted change.
`graph --json` also lists `workspace_inputs`: each target's
`[targets.<name>.cache] workspace_include` globs. Declare there any file a
target reads from another project (an `include_str!`, a schema, a fixture), so
the cache key covers it and sparse-checkout tools see the dependency.

In a Git sparse checkout (`core.sparseCheckout`), a `depends_on` whose project
directory is not checked out is dropped instead of failing discovery; one
whose directory is present but lacks the target is still an error.

## Select projects

Selection syntax is shared by ordinary target commands:

```text
//services/api       one exact project
//services/...       every project below a path
//...                every project in the workspace
./...                every project below the current directory
.                    the project containing the current directory
-//vendor/...        exclude a project subtree
```

Examples:

```console
aster test //services/api
aster test //services/...
aster test ./...
aster test --all
aster test //... -//vendor/...
aster lint --all --lang rust,nodejs
```

Dependencies are included by default. `--no-deps` limits execution to the
selected projects. `--dependents` also includes projects that depend on the
selection.

## Build, lint, format, type-check, and test

Target names are invoked directly:

```console
aster build --all
aster lint --all
aster format --all
aster typecheck --all
aster test --all
aster test //services/api --no-deps
aster build //libs/core --dependents
aster test --all --warnings-as-errors
```

Only projects exposing the requested target participate; the rest are skipped.
If none of the selected projects define the target, the run fails. Pass
`--allow-empty` to succeed with every project skipped:

```console
aster tset --all --allow-empty
```

A target named like a built-in command can be invoked through the escape hatch:

```console
aster target services //tools/example
aster target logs //tools/example
```

Different targets can share one dependency-aware run:

```console
aster run //services/api:test //libs/core:build //tools/cli:lint
aster run //services/api:test //libs/core:build --no-deps
```

Useful global output flags include `--verbose`, `--quiet`, `--json`,
`--full-logs`, and `--no-cache`. Global flags can appear before or after the
command.

## Run only work affected by Git changes

```console
aster affected test --base=main
aster affected test --base=origin/main --dependents
aster affected lint --base=HEAD --dry-run
aster affected test --base=main --only-affected-files
aster affected test --base=main --related
aster affected test --base=main --warnings-as-errors
```

Affected analysis compares against the merge base of `HEAD` and `--base`, then
adds uncommitted changes. `--head <ref>` compares committed refs explicitly.
`--dry-run` previews selection. CI checkouts need enough Git history to
resolve the merge base.

For CI fan-out, `aster affected test --base=main --related --matrix` prints a
JSON array with one row per configured lane (`[affected.lanes.<name>]`) that
has work: `lane`, `name`, `target`, `toolchains`, plus the lane's `matrix`
fields. Run each row with `aster affected test --base=main --related --lane
<lane>`. `--all` treats every project as changed, for scheduled full runs. A
target's `cache.workspace_include` files also select it when they change.
`--matrix --plan-out plan.json` stores every lane's plan and each job can run
`--lane <lane> --plan-in plan.json` to skip the analysis; a plan whose key
(commits, mode, flags, changed files, Aster version) differs, or a missing
lane or file, logs one line and analyses instead.

`--only-affected-files` narrows targets that declare the `files_list`
capability to each project's changed files: the requested target and any
same-project target it depends on (so a `test-ci` wrapper that depends on
`//self:test` narrows `test`). A requested target with no relevant files is
skipped. Under `--dependents`, a project selected only as a dependent, or whose
dependency also changed, runs in full; without it each project runs on its
own changed files. `--dry-run` shows each chosen command and why.

Rust `cargo test` and `cargo nextest run` targets run only related tests: unit tests filtered to the
modules that transitively import a changed module, integration tests that
changed or import one, and workspace members that depend on a changed crate.
Manifest, lockfile, toolchain, build-script and library-root changes, and any
change that maps to no test, run the original command.

`--related` runs only the tests a change reaches, across projects, with no
target configuration:

```console
aster affected test --base=main --related
aster affected test-ci --base=main --related --dry-run
```

Aster parses Elixir, TypeScript/JavaScript, Go and Python sources, maps the
diff's hunks to the functions, types and tests they touch, and follows
references to the affected tests. `mix test`, Vitest/Jest/Mocha, `bun test`,
`go test` and `pytest` commands run narrowed to those tests (Go by test
name); a `{files}` placeholder receives the selected test files. Package
scripts get the files as `npm test -- <files>` but `pnpm test <files>`
(pnpm, yarn and bun would pass a `--` on to the runner). An `npm`/`pnpm`
script that chains commands with `&&` (`pnpm test-ci` = `pnpm test:unit &&
tsc --noEmit`) is expanded through the scripts it calls: each runner
(including `node --test` and `tsx --test` with files or globs) runs only the
selected files, a runner that selects none is dropped, other commands are kept
(started with `pnpm exec`/`npm exec -c`), and a target left with no runner is
skipped, so keep non-test checks in `lint`/`build`. A narrowed run disables coverage
(thresholds measure a whole suite): Vitest gets `--coverage.enabled=false`,
Jest `--coverage=false`, pytest `--no-cov`, and `mix test` drops `--cover`; a `--retry-failed`
rerun does the same. A command behind a
wrapper program (`scripts/with-rust-toolchain cargo test`,
`mise exec node@24 -- vitest run`) is narrowed only when the root
`aster.toml` lists the wrapper: `[affected.related]`, `wrappers = [
"scripts/with-rust-toolchain", { program = "mise", until = "--" } ]`. Listed
wrappers apply to test result capture and `--retry-failed` too (report flags and
rerun selections go after the wrapped runner, the wrapper stays in front); a
runner behind an unlisted wrapper records no tests and cannot be retried or
quarantined. A package script chain (`npm`/`pnpm`) is run step by step when
capture or `--retry-failed` is on: each runner step has its own report, a
failing test is retried in its step only and the chain goes on, other steps run
as written; a chain Aster cannot read (cd, pre/post hook, cycle, `||`/`;`/pipe)
is reported by `uncaptured-test-results`.
Parsed source facts are cached under `<cache dir>/related-facts/` so warm
runs parse only changed files (`--no-cache` skips it). Dependents
run only when they refer to something that changed, so do not combine it
with `--dependents`. Comment-only changes select nothing. Manifests,
lockfiles, tool configuration, files no source names, changes that reach no
test, and dependencies across languages run the project in full.
A project that depends on another without importing it (its tests launch
that project's binary or read its files) runs in full when the dependency
changes, unless its `aster.toml` says which sources use it:
`[consumes."//services/gateway"]` with `infer = true` (definitions whose
string literals name a path inside the dependency) and/or `files = [globs]`
(sources relative to the project; `//` starts at the workspace root). Those
definitions and the tests that reach them run, and the narrowing carries on
to the project's own dependents. The key must be listed in `depends_on`; an
entry that finds nothing runs the project in full, and `--dry-run` says why.
A test target that reads files a project depending on it owns should not be
a dependency of that project's target (the edge is a cycle, and the
dependency's changes start the reader's lane). Declare
`selected_by = ["//services/gateway:test-ci"]` on the test target instead: it
joins every run of the named target, in that run's lane, without an edge.
A shard project whose target is a one-liner such as
`bash -c 'cd ../core && MIX_TEST_PARTITION=1 exec mix test --partitions 2'`
runs its slice of the tests selected in `//core`, and test targets that the
requested target depends on in other projects are narrowed the same way.
`--dry-run` shows each narrowed command and the reference chain behind
every selected test file.

`--related` treats a string literal naming a workspace path as a read. Correct it
with comments in any language: `aster: not-a-read` (applies to the line it
trails, or the next code line; literals there name nothing) and
`aster: reads <path>...` (inside a definition or on the line before it;
workspace-relative paths or globs the definition reads, seeded like a literal).
Adding, changing or removing one selects the tests that reach its definition.
`aster check` lints the configuration and annotations (rules
`unnarrowable-test-command`, `suspicious-path-literal`, `bad-consumes`,
`orphan-test-target`, `stale-annotation`, `stale-allow-orphan`,
`stale-allow-unnarrowable`, `uncaptured-test-results` (a test target whose
per-test results Aster cannot capture, so retry and quarantine do nothing; fix
it by listing the wrapper, putting the runner in the target or declaring
`[targets.X] report`), `unquarantinable-test-results` (partial results or an exit code that is not the
runner's, so quarantine cannot excuse a failure), `unretryable-test-target`
(`--retry-failed` cannot rerun a failed test: `cargo test` without
`--no-fail-fast`, `-x`, `--bail`, scripts), `stale-allow-no-test-results`;
`unnarrowable-test-command` also flags an `--entry` target that runs a script
file or a package script Aster cannot read; `--strict`, `--rule <id>`,
`--entry <target>`, global `--json`; exit 0 clean or warnings only, 1 for
errors or any finding with `--strict`, 2 for a configuration error). Root
`aster.toml` `[check] entries = [..]` / `allow_orphans = [..]` / `allow_unnarrowable = [..]` (a command fixed on purpose, such as one bring-up proof or a model checker; never "not worth narrowing") / `allow_no_test_results = [..]` (a target that runs no per-test runner) / `disable = [..]` configure it.

Workspace paths can be excluded from affected analysis in root `aster.toml`:

```toml
[affected]
ignore = ["docs/generated/**", ".agents/**"]
```

## Watch targets while editing

```console
aster watch //services/api:build
aster watch //services/api --target test
aster watch //services/api:dev --debounce 500ms
aster watch //services/api:build --no-initial
```

Watch mode observes the selected targets and their transitive dependencies.
Relevant changes rerun ordinary targets. Targets configured with `stream = true`
stay running and restart after relevant changes.

Root configuration can extend ignores, suppress generated feedback paths, and
set the default debounce:

```toml
[watch]
ignore = ["coverage/**"]
suppress_paths = ["services/web/priv/static/assets/**"]
debounce_ms = 300
```

## Run long-lived development services

Services map stable names to `stream = true` targets in root `aster.toml`:

```toml
[dev.ports.api]
allocation = "dynamic"
range = [4000, 4099]
preferred = 4000

[dev.ports.web]
default = 3000
offset_from = "api"
offset_base = 4000

[dev.services.api]
target = "//services/api:dev"
port = "api"
port_env = { PORT = "api" }
order = 10

[dev.services.web]
target = "//services/web:dev"
port = "web"
port_env = { PORT = "web" }
env = { API_URL = "http://localhost:{ports.api}" }
order = 20

[dev.ports.intern-control]
default = 5001

[dev.service_groups]
main = ["api", "web"]
intern = { services = ["intern-postgres", "intern-api", "intern-web"], control_port = "intern-control" }
```

Run the default stack or one named group:

```console
aster services up
aster services up intern
aster services up --dry-run
aster services up --no-ui
aster services up --no-watch
aster services up main --proxy
```

With no group argument, the `main` group and services absent from every group
run. If no `main` group exists, all ungrouped services run. An explicit group
runs exactly that group. The default terminal UI supports service tabs, search,
scrolling, restart, wrapping, copy, and browser opening; `?` shows its controls.
`--no-ui` emits line-oriented logs for non-interactive environments.
Array groups use the global `[dev].control_port`. A detailed group may override
it with its own named `control_port`, so multiple groups can run concurrently.
Static ports retain their configured values. Dynamic named ports are selected
from their ranges as one collision-free bundle per supervisor and released at
exit. Use `port_env` for direct numeric environment values and `{ports.name}`
inside `env` or target commands for URLs and other composite values.

A service may configure an optional target under `[dev.services.<name>.proxy]`
with a distinct named `upstream_port` and proxy-specific `env`. `services up
<group> --proxy` keeps the service's advertised named port on the proxy and
moves only the underlying service to the upstream port. Other services and
`services ports` still resolve the original service port. Proxy env supports
`{proxy.listen_port}` and `{proxy.upstream_port}`; Aster also supplies the
matching `ASTER_PROXY_*` variables. Without `--proxy`, the declaration is inert.

## Serve trusted local HTTPS

Use a `tls_proxy` service when browsers need a trusted `.dev` or other HTTPS
origin. The edge uses named Aster ports for upstreams and belongs in service
groups like an ordinary service.

```toml
[dev.ports.https]
default = 8443

[dev.services.local-edge]
port = "https"
tls_proxy = { certificate_hosts = ["app.example.test", "*.local.example.test"], open_host = "app.example.test", dns_domain = "example.test", routes = [{ host = "app.example.test", upstream_port = "web" }, { host_suffix = ".local.example.test", open_host = "demo.local.example.test", upstream_port = "api" }] }
```

```fish
brew install mkcert dnsmasq
aster services tls setup local-edge
aster services up
```

Setup explicitly installs the mkcert local CA and writes the certificate under
`.aster/tls/local-edge/`. Normal service startup never installs packages,
changes trust stores, or edits DNS. Configure wildcard DNS separately so the
configured `dns_domain` resolves to `127.0.0.1`. If Chrome still reports
`ERR_NAME_NOT_RESOLVED`, fully quit and reopen Chrome and disable Secure DNS if
it is bypassing the system resolver.

For a selected TLS edge, `[open]` on an upstream service uses its HTTPS route.
Exact routes infer the hostname from `host`. To publish an open URL for a
suffix route, configure a concrete `open_host` matching the suffix and
certificate.

## Read service logs and clear occupied ports

Service output is persisted at
`.aster/logs/<worktree>/<service>/logs.txt`. Each file is capped at 10 MiB.

```console
aster services logs api
aster services logs api | grep ERROR
aster services logs api > api.log
```

Interactive `services logs` output honors `$PAGER`, then tries `less` and
`more`. Piped or redirected output is raw log text on stdout.

Configured development ports can be inspected or cleared:

```console
aster services ports
aster --json services ports
aster services kill-ports --dry-run
aster services kill-ports
aster services kill-ports api web 4011
```

Named ports come from `[dev.ports]` and this worktree's active or crash-left
dynamic allocation manifests. Explicit numeric ports can be inspected or
cleared outside an Aster workspace. `kill-ports` also stops the supervisor
holding those port leases. `services down` and `services daemon stop` still do
not.

`services ports` reports each supervisor instance separately. Human output
maps primary ports to service names; JSON includes `active`/`orphaned` status,
service mappings, and the complete named-port map for scripting.

## Read target logs and manage the cache

Ordinary completed targets have a separate execution-log store:

```console
aster logs
aster logs //services/api:test
```

`aster logs` refers to target execution, while `aster services logs <name>`
refers to a supervised long-lived service.

```console
aster cache status
aster cache status //services/api:test
aster cache status //services/api:test --inputs
aster cache clear //services/api:test
aster cache clear
aster cache prune --max-size 10GB --max-age 14d
aster cache stats
aster srv login
aster srv whoami
aster results flaky
aster results quarantine
aster test //services/api --no-cache
```

`aster cache prune` drops action-cache manifests by age and then by least
recent access (file mtime), and deletes blobs no surviving manifest still
references. Sizes accept bytes or `KB`/`MB`/`GB` (powers of 1024); ages accept
`s`/`m`/`h`/`d`. `0` disables that limit. The same limits live in the root
`aster.toml` as `[cache] max_size` and `max_age` (defaults `10GB` and `14d`).
A run prunes automatically when the local blob store is over that cap.

The cache stores successful runs as content-addressed artifacts. A later
run with the same inputs restores declared outputs and skips execution.
Failures are not stored. `aster cache status` lists the artifact index:
address, key, created time, output count, output bytes, and exit code.
`--json` prints `{"cache_dir","targets":[...]}`. `aster cache clear //proj`
removes that project's index entries; `aster cache clear //proj:target`
removes one address. Blobs stay until `aster cache prune`.
`.aster/cache/cache.json` is obsolete and unused; Aster neither reads nor
writes it.

`aster srv login` signs a laptop or devbox in to the aster-srv named by
`ASTER_SRV_URL`. It opens your browser, you sign in and confirm only if the
page shows the code the terminal printed. In a remote shell (SSH, a devbox;
`--no-browser`, or chosen automatically) it prints a URL and you paste back
the one-time code the page shows. With no terminal to paste into (an
agent's shell, a script), run `aster srv login --no-wait`, show the person
the printed URL, then run `aster srv login --code <CODE>` with the code the
page shows them (within 10 minutes). `aster srv logout` signs out everywhere;
`aster srv whoami` prints the signed-in email and expiry.
Aster stores a read-only token under
`$XDG_CONFIG_HOME/aster` (else `~/.config/aster`, mode 0600) until it
expires. A later `aster run` with `ASTER_SRV_URL` set then reads the remote
cache with no extra variable. Signed out, the run prints
`not signed in; run aster srv login` once and continues locally.

`aster cache status <target> --inputs` prints every component of that target's
cache key: salt, platform, hashed files, command, dependency hashes, tracked
environment variables, and runtime inputs, then the key execution stores.
Environment values and runtime command output are shown as SHA256 hashes, never
raw. `--json` emits `{key, salt, platform, files, command, deps, env, path_env, runtime}`.

## Configure custom projects and targets

`aster init` creates a workspace file. `aster project init .` creates starter
project configuration. A project-level `aster.toml` can define dependencies,
targets, aliases, cache inputs, outputs, and capabilities:

```toml
name = "api"
depends_on = ["//libs/core"]

[targets.lint]
command = "npm run lint"

[targets.test]
command = "npm test -- {files}"
depends_on = ["//self:build", "//libs/core:build"]
capabilities = ["files_list"]
files_glob = "**/*.test.ts"

[targets.test.cache]
enabled = true
include = ["config/**/*.json"]
env = ["CI"]
outputs = ["coverage/summary.json"]
```

Target commands use shell-style quoting but execute the parsed program directly.
Pipes, redirects, substitutions, and `&&` require an explicit shell command such
as `sh -c 'generator | formatter > output'`, or separate targets joined with
`depends_on`. Configuration loading (including `aster list` and `aster graph`)
fails if a target command contains an unquoted `|`, `&`, `;`, `<`, `>`, `$(`,
backtick, or a line break between two words, because Aster would pass it to the program as a literal argument;
quote it if the program should receive it literally. `{files}` is expanded safely only
for targets declaring `files_list` and must occupy a standalone argument.
Captured targets receive a closed stdin, so tools that prompt on a TTY fail
instead of hanging; `stream = true` and `aster <target> --stream` inherit the
caller's terminal.

## Common end-to-end flows

Understand and validate an unfamiliar workspace:

```console
aster list --json
aster graph //services/api:test
aster affected test --base=main --dependents --dry-run
aster affected test --base=main --dependents
```

Develop with a local stack and inspect a failure:

```console
aster services up
aster services logs api | grep -i error
aster test //services/api --full-logs
aster logs //services/api:test
```

Run a broad local quality pass:

```console
aster format --all
aster lint --all --warnings-as-errors
aster typecheck --all
aster test --all
aster build --all
```

## More command detail

```console
aster --help
aster <command> --help
aster services --help
aster services up --help
```

Help output is the exact reference for the installed Aster version. This guide
is emitted by that same binary with `aster --skills` and requires no workspace.
