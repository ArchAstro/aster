# Aster

[![CI](https://github.com/ArchAstro/aster/actions/workflows/ci.yml/badge.svg)](https://github.com/ArchAstro/aster/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/ArchAstro/aster)](https://github.com/ArchAstro/aster/releases/latest)
[![License: MIT](https://img.shields.io/github/license/ArchAstro/aster)](LICENSE)
[![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](Cargo.toml)

![A luminous aster-shaped constellation connecting many project nodes into one dependency-ordered build](docs/images/aster-banner.jpg)

Aster is a build orchestrator for polyglot monorepos. It discovers projects
across languages, connects their dependencies into one graph, and runs work in
the correct order while independent targets execute in parallel.

```console
aster test --all
aster build //services/api
aster affected test --base=main
```

### Go tests with shell setup

When setup exports build flags or starts fixtures with an EXIT cleanup trap,
use the explicit external-Go boundary:

```toml
[targets.test]
command = "bash -ec 'source setup.sh; aster exec-go-test -- -count=1 ./...'"
```

`affected --related` records a deferred selection in the dry-run command; it
never executes setup during planning. At runtime the owning shell performs
setup, then Aster checks buildability with `go list` and runs external `go test`
in that shell's exported environment and current directory. The shell waits
and retains its cleanup trap. Do not use `exec` if the shell must run an EXIT
trap. This boundary deliberately bypasses shell functions and aliases named
`go`; unmarked shell commands retain their existing behavior and conservative
full-suite fallback. Without a related selection the helper runs the supplied
Go test arguments unchanged. Unknown buildability falls back to the full
invocation, and failure to start Go remains an error. Deferred rewriting requires
static arguments and a resolvable running Aster executable. Shell-active argument
forms (including variables and package globs) retain the original command rather
than being converted to literal arguments. Ordinary Aster commands do not expand
shell syntax; expansion requires an explicit shell such as `bash -ec` above.

New to Aster? Follow the [end-to-end getting started tutorial](GETTING_STARTED.MD)
to create a workspace, connect project dependencies, build, test, cache, watch,
and run only affected projects.

[Install](#installation) · [Quick start](#quick-start) ·
[Configuration](#project-configuration) · [Contributing](CONTRIBUTING.md) ·
[Support](SUPPORT.md) · [Security](SECURITY.md)

## Why Aster

- **One graph across languages.** Rust, Node.js, Go, Python, Elixir, Java,
  Kotlin, and Ruby projects can depend on one another while each ecosystem
  keeps using its native tools.
- **Correct work, maximum concurrency.** Prerequisites run first; unrelated
  targets run together; failures stop the work that depends on them.
- **Fast local feedback.** Content-aware caching, affected-project selection,
  and watch mode avoid repeating work that cannot change the result.
- **A single development cockpit.** `aster services up` supervises long-lived
  services with focused logs, restarts, search, and collision-free ports.
- **A graph you can inspect.** `aster list`, `aster graph`, and `aster why`
  explain what Aster found and why a target will run.

### Why the name?

*Aster* comes from Ancient Greek *astḗr* (ἀστήρ), meaning “star.” The flower
took the same name from its radiating, star-shaped head. The metaphor fits a
monorepo: each project is a point in a larger constellation, dependencies draw
the lines between them, and Aster turns that graph into one coordinated build.
The word history is documented by the [Online Etymology Dictionary](https://www.etymonline.com/word/aster)
and the flower form by the [Chicago Botanic Garden](https://www.chicagobotanic.org/plant-information/plant-profiles/aster).

## Aster at work

A single command builds FirstLanding's Elixir, TypeScript, and Go projects in
dependency order while independent work runs in parallel:

![Aster completing a dependency-ordered FirstLanding build across Elixir, TypeScript, and Go projects](docs/images/firstlanding-build.png)

For local development, `aster services up` keeps the platform and web services
in one dashboard with focused logs, service switching, search, restart, and
mouse controls:

![Aster supervising four FirstLanding development services with the platform log selected](docs/images/firstlanding-services.png)

The [screenshot fixtures](docs/screenshots/README.md) use the real Aster binary
against a synthetic, FirstLanding-shaped workspace, so these images can be
regenerated without private source code or credentials.

## Installation

### Homebrew

```console
brew install ArchAstro/tools/aster
```

The tap installs macOS (x86-64 and Apple Silicon) and Linux x86-64. It has no
Linux arm64 formula. On Linux arm64, use the release tarball or mise.

### mise

```console
mise use github:ArchAstro/aster@latest
```

That writes the current directory's `mise.toml`. `aster` is then available in
that project once mise is activated in your shell. For every directory, use
`mise use -g github:ArchAstro/aster@latest`.

mise installs the GitHub release archive for this machine, including
`aster-linux-arm64` and the macOS archives. `@latest` follows mise's
`minimum_release_age` (24 hours by default), so a release from today may not
be selected until it is old enough. Pin a version without the leading `v`:
`mise use github:ArchAstro/aster@0.30.1`.

### Release archives

Prebuilt archives are on [GitHub Releases](https://github.com/ArchAstro/aster/releases).
Windows is not currently built or tested. Each tagged release includes:

- `aster-linux-x64.tar.gz` (Linux x86-64)
- `aster-linux-arm64.tar.gz` (Linux arm64)
- `aster-darwin-x64.tar.gz` (macOS x86-64)
- `aster-darwin-arm64.tar.gz` (macOS Apple Silicon)
- `aster-windows-x64.tar.gz` (Windows x86-64)

Linux arm64 users should use the `aster-linux-arm64` tarball rather than apt
or dnf. Those native packages, and the Homebrew tap, are x86-64 only on Linux.

Each release also attaches `SHA256SUMS` and `aster-archive-keyring.asc` (the
package signing public key). `SHA256SUMS` lists every release asset, so check
the archive you downloaded and ignore the rest (replace `VERSION`):

```console
curl -fsSL -O https://github.com/ArchAstro/aster/releases/download/vVERSION/SHA256SUMS
curl -fsSL -O https://github.com/ArchAstro/aster/releases/download/vVERSION/aster-linux-arm64.tar.gz
sha256sum --check --ignore-missing SHA256SUMS
tar -xzf aster-linux-arm64.tar.gz aster
sudo install -m 0755 aster /usr/local/bin/aster
```

The archive also contains `LICENSE` and `THIRD_PARTY_NOTICES.md` (licenses of
the bundled dependencies). Extract only `aster`, as above, so a checkout's
copies are not overwritten. On macOS, keep the line for the
archive you downloaded and run `shasum -a 256 -c SHA256SUMS`, then install
that `aster` binary the same way.

### From source

Aster requires Rust 1.88 or newer.

```console
cargo install --git https://github.com/ArchAstro/aster.git --locked aster
```

The package name is required because the workspace also builds `aster-srv`.
Pin a tagged release with `--tag vX.Y.Z` (for example `--tag v0.30.1`) before
the package name.

### Native Linux packages

Tagged releases also include native x86-64 packages for Debian/Ubuntu, RPM-based
distributions, and Arch Linux. These packages target x86-64 Linux with glibc
2.35 or newer. They are not built for arm64: arm64 users should use the
`aster-linux-arm64` tarball rather than apt or dnf.

For Debian and Ubuntu x86-64, add the signed Aster repository and install by
package name:

```console
sudo install -d -m 0755 /usr/share/keyrings
sudo curl -fsSL https://archastro.github.io/aster/aster-archive-keyring.gpg -o /usr/share/keyrings/aster-archive-keyring.gpg
sudo curl -fsSL https://archastro.github.io/aster/apt/aster.sources -o /etc/apt/sources.list.d/aster.sources
sudo apt update
sudo apt install aster-archive-keyring aster
```

For Fedora and other RPM-based x86-64 distributions:

```console
sudo curl -fsSL https://archastro.github.io/aster/rpm/aster.repo -o /etc/yum.repos.d/aster.repo
sudo dnf install aster
```

You can also download a native x86-64 package from the GitHub release. The AUR
`aster-bin` package is not published until `AUR_PUBLISH_ENABLED` is set, so
Arch installs use `pacman -U`:

```console
sudo apt install ./aster_VERSION_amd64.deb
sudo dnf install ./aster-VERSION-1.x86_64.rpm
sudo pacman -U ./aster-VERSION-1-x86_64.pkg.tar.zst
```

### Upgrade and uninstall

- Homebrew: `brew upgrade aster` / `brew uninstall aster`
- mise: `mise upgrade github:ArchAstro/aster` / `mise uninstall github:ArchAstro/aster` and `mise unuse github:ArchAstro/aster` (add `-g` if the install was global)
- Release archive: download a newer archive and replace `aster`; delete that binary to uninstall
- APT: `sudo apt update && sudo apt install --only-upgrade aster` / `sudo apt remove aster`
- DNF: `sudo dnf upgrade aster` / `sudo dnf remove aster`
- Arch release package: `sudo pacman -U` of a newer package / `sudo pacman -R aster`
- From source: rerun the `cargo install` command above / `cargo uninstall aster`

## Quick start

Run the same target across a workspace:

```console
aster test --all
aster build --all
aster lint --all
```

Select projects by address, directory, or the current directory:

```console
aster test //services/api
aster build //libs/core //libs/utils
aster test .
aster test 'services/*'
```

Dependencies run by default. Use `--no-deps` to omit them or `--dependents` to
include reverse dependencies. A target that no selected project defines fails;
pass `--allow-empty` to succeed with every project skipped. Projects that omit
the target are still skipped when at least one selected project defines it.

Run different targets in one dependency-aware invocation:

```console
aster run //services/api:test //libs/core:build //tools/cli:lint
```

Explore what Aster discovered:

```console
aster list
aster graph
aster graph //services/api:build
aster why //services/api:test //libs/core:build
```

Use `aster --help` and `aster <command> --help` for the complete CLI reference.
`aster --skills` prints a workspace-independent Markdown usage guide covering
project selection, common targets, affected runs, watching, services, logs,
caching, and configuration. It is suitable for supplying directly to an LLM.

## Supported languages

| Language | Marker | Common detected targets |
| --- | --- | --- |
| Rust | `Cargo.toml` | deps, build, test, lint, format, clean |
| Node.js | `package.json` | deps, build, test, lint, format, clean |
| Go | `go.mod` | deps, build, test, lint, clean |
| Python | `pyproject.toml` | deps, build, test, lint, format, clean |
| Elixir | `mix.exs` | deps, build, test, lint, format, clean |
| Java | Gradle/Maven plus `.java` | deps, build, test, lint, format, clean |
| Kotlin | Gradle/Maven plus `.kt` | deps, build, test, lint, format, clean |
| Ruby | `Gemfile`, `*.gemspec` | deps, build, test, lint, format, dev, clean |

Detected targets depend on the tools and scripts present in each project.
Node.js projects use the `packageManager` field or lockfile to choose npm or
pnpm. Workspace members inherit their workspace root's package manager.
Java and Kotlin are detected independently from their build system, so one
Gradle or Maven project may report either or both languages. Kotlin DSL files
such as `build.gradle.kts` configure the build and do not by themselves make a
project Kotlin. Use `--lang java` or `--lang kotlin` across either build system.
Gradle and Maven projects prefer their checked-in wrappers and scope module
targets to the native multi-project build or reactor, which remains responsible
for ordering dependencies within that build. Pure aggregator roots and embedded
Maven integration-test fixtures are not exposed as standalone projects. In a
directory containing both Gradle and Maven configuration, Maven takes precedence
so the project has one unambiguous Aster address. A colocated `package.json`
similarly keeps the existing Node.js project rather than creating a conflicting
Gradle address.
Ruby projects use Bundler when a Gemfile is present and detect conventional gem
builds, Rake/Minitest, RSpec, Rails tests and servers, and RuboCop. A colocated
gemspec is the canonical marker for a packaged gem, while Rails and gem projects
take precedence over colocated JavaScript asset packages at the same
directory-based Aster address. Ruby config is parsed statically and is never
evaluated during discovery.

## Project configuration

Place `aster.toml` beside a project's language marker:

```toml
name = "api"
depends_on = ["//libs/core:build"]

[targets]
lint = "npm run lint"
check = { alias = "test" }

[targets.test]
command = "npm test -- {files}"
depends_on = ["//self:build"]
capabilities = ["files_list"]
files_glob = "**/*.test.ts"
exclusive_resources = ["database"]

[targets.test.cache]
enabled = true
include = ["config/**/*.json"]
exclude = ["**/*.generated.ts"]
env = ["CI"]
outputs = ["coverage/summary.json"]
```

A project-level `depends_on` is applied as `<project>:build` to that project's
`build`, `test`, and `lint` targets, and to every target defined or overridden
in this file, except `deps`. It is kept alongside each target's own
`depends_on`. A detected-only target such as `format` or `clean` is unchanged
unless this file overrides it. A target that joins `<project>` with
`selected_by`, and a target that runs that joiner, do not gain the edge:
`selected_by` would otherwise pull `<project>:build` into the joined run.

Run `aster project init` to generate a starter file.

Target commands are parsed like a shell command line for quoting, escaping, and
leading `NAME=value` environment assignments, but they are executed directly.
Shell operators such as pipes, redirects, `&&`, substitutions, and glob
expansion are not interpreted.

Because `a && b` would run `a` with `&&`, `b` and b's arguments as extra
arguments, Aster refuses to load a target command that contains an unquoted
`|`, `&`, `;`, `<` or `>` (for example `&&`, `||`, `|`, `;`, `&`, `>`, `>>`,
`<`, `2>`, `2>&1`, `2>/dev/null`), an unquoted `$(…)` or backtick
substitution, or an unquoted line break between two words in a multi-line
command (a shell would start a second command there; Aster would pass the next
line as arguments). Leading and trailing line breaks and `\` line
continuations are fine. The error names the target, its `aster.toml`, and the word.
Every command that reads configuration fails, including `aster list` and
`aster graph`. Operators inside quotes or escaped with a backslash are literal
arguments and are accepted, so `grep '|' notes.txt` is fine.

To run several steps, either split them into targets joined with `depends_on`,
which gives each step its own log and cache entry, or invoke a shell
explicitly:

```toml
[targets.generate]
command = "sh -c 'generator | formatter > src/generated.rs'"
cache = { enabled = false }

[targets.e2e]
command = "mix test test/e2e_test.exs"
depends_on = ["//self:format-check"]

[targets.format-check]
command = "mix format --check-formatted test/e2e_test.exs"
```

Captured targets receive a closed stdin, so tools that prompt on a TTY fail
instead of hanging behind Aster's progress UI. Streaming targets
(`stream = true`, or `aster <target> --stream`) inherit the caller's terminal.

Only the `files_list` capability is supported. When present, `{files}` is
required to be a standalone command argument and is safely expanded into
individual path arguments. It cannot be embedded in a quoted shell script or
combined argument, used as the executable, or passed directly through a command
interpreter. Use a fixed wrapper executable for more complex handling.
Affected paths are filtered by `files_glob`.
Unknown fields, capabilities, dependencies, and invalid globs are configuration
errors.

### Cargo workspace ownership

Declare workspace-wide commands once in the Cargo root's `aster.toml`:

```toml
[cargo.workspace]
targets = ["deps", "build", "lint"]

[targets.deps]
command = "cargo fetch --locked"

[targets.build]
command = "cargo build --workspace --locked"
depends_on = ["//self:deps"]

[targets.lint]
command = "cargo clippy --workspace --all-targets --locked -- -D warnings"
depends_on = ["//self:deps"]
```

Each listed target needs an explicit command at the Cargo root, including a
virtual root with no `[package]`. Aster generates dependency-only entry points
for every member. Selecting the root and several members runs each owner once
per invocation. Member definitions with the same name are configuration errors;
remove those definitions when adopting ownership. Use a different target name
for a distinct build variant. Unlisted targets, including package tests, retain
their commands. Existing `alias` targets still copy commands rather than share
execution ownership.

Discovery reads local manifests through Aster's existing Rust dependency tracking;
`list`, `graph`, `check`, affected planning, and independent non-Rust targets do
not require Cargo. Workspace member globs, exclusions, local path dependencies
(including inherited, renamed, and target-specific paths), and explicit
`package.workspace` locations determine ownership. All owned members must be
present and discoverable. Aster does not resolve registry packages, evaluate
features or target conditions, fetch dependencies, or update lockfiles during
discovery. Cargo handles package resolution and compilation when a Rust command
runs; a non-Rust target with a Rust prerequisite still requires that command.
Aster removes inferred build prerequisites between members of an owned workspace
because Cargo compiles those dependencies itself; explicit prerequisites remain.

The owner's cache and affected-file scope includes member manifests and authored
files, including embedded assets and custom Cargo target sources. Member walks
respect ignore files and exclude nested projects and Cargo's output directory;
the `deps` target only adds member manifests. Output exclusion recognizes the
default `target/`, `CARGO_TARGET_DIR` / `CARGO_BUILD_TARGET_DIR`, and the applicable
Cargo config's `build.target-dir`. Command-specific output overrides must also be
excluded with ignore rules or the target's `cache.exclude`. Existing explicit cache inputs,
environment/runtime settings and outputs remain supported. Build scripts that
read files outside member directories must declare those files with `cache.include`
or `cache.workspace_include`. Commands are used as written: ownership does not
add `--workspace`, change profiles, or merge differently named operations.

### Dependency-only targets

Omit `command` to define an entry point that waits for other targets:

```toml
[targets.verify]
depends_on = ["//services/api:lint", "//services/api:test"]
```

It launches no process, takes no execution permit, and stores no separate result
in the artifact cache. A failed prerequisite fails the entry point; downstream
cache keys still depend on its prerequisites. At least one dependency is required.
`--no-deps` is rejected if it would omit a required prerequisite. Use `--no-stream`
with dependency-only entry points, including generated Cargo member targets;
streaming directly executes a single command without the dependency graph.

### Cache behavior

Aster's local cache stores successful target executions as content-addressed
artifacts and restores declared outputs on a hit. The default cacheable target
names are `deps`, `build`, `test`,
`lint`, `format`, `typecheck`, and `check`. Other targets must opt in with
`cache.enabled = true`. Set `enabled = false` to opt out.

Inferred Elixir `deps` targets opt out: standalone projects and umbrella roots
always run `mix deps.get`. Their dependency files live in the native cache;
replaying a successful result would not restore them when that cache is empty.
Mix checks the existing files on warm runs and fetches missing dependencies.
Targets depending on this uncached prerequisite also execute instead of reusing
Aster results, since their cache keys require prerequisite hashes. Mix still
reuses its native dependency and compiler caches.

GitHub Actions can warm native tool caches (Cargo registry, npm, and the
rest) with `aster ci cache-plan`, and share the artifact cache through
`ArchAstro/aster/action`. See
[GitHub Actions](docs/ci/github-actions.md#artifact-cache-l1).

Every cache key includes `platform:<os>-<arch>` (for example `platform:linux-x86_64`), so an artifact built on one OS and CPU architecture is never restored on another.

Go, Node.js, Elixir, Rust, and Python targets other than `deps` hash every non-ignored file in the project. A change to testdata, a `//go:embed` file, a `.mjs` / `.css` / `.vue` module, Elixir `priv` or `test/support`, or a tool config (`vite.config.js`, `rustfmt.toml`, `clippy.toml`) misses the cache. `exclude` removes paths from that set and wins over the default. Cacheable `deps` targets stay limited to lockfiles and toolchain files, so a source edit does not reinstall dependencies. The hasher skips tool caches (`node_modules`, `.venv`, `__pycache__`, `.pytest_cache`) at any depth, and `target`, `_build`, `deps`, `dist`, and `build` only at the project root, so `src/build` stays an input. Declared `[targets.*.cache] outputs` are not inputs either. `include` can name a file inside one of those directories. A build does not invalidate itself.

`include`, `exclude`, and `env` extend a target's detected cache inputs.
An `env` name ending in `*` matches every variable that starts with the name
without that `*`, sorted by name. `FOO_*` hashes `FOO_A` and `FOO_B` and
ignores `BAR`. A name without a trailing `*` is exact. Plugins use the same
syntax; Gradle tracks `ORG_GRADLE_PROJECT_*`.

`workspace_include` extends the inputs with files outside the project, relative to
the workspace root, so a member can name a root `Cargo.lock` or
`tsconfig.base.json` that `include` cannot see. Those paths are hashed with a
`ws:` prefix and do not collide with a file of the same name in the project.
`aster affected` also selects the target when one of these files changes
([Inputs outside the project directory](#inputs-outside-the-project-directory)).
Declare any file a target reads from another project here, such as an
`include_str!` of a sibling's generated JSON: the cache key then covers it, and
`aster graph --json` reports it under `workspace_inputs`, so tools that build
sparse checkouts from the graph include it.

In a Git sparse checkout (`core.sparseCheckout`), discovery drops a
`depends_on` whose project directory is not checked out. A dependency whose
directory is present but does not define the target is still an error.

A Cargo workspace member also hashes the workspace-root `Cargo.toml` and
`Cargo.lock`, plus `rust-toolchain.toml` and `.cargo/config.toml` for targets
other than `deps`. A nested Node project hashes a root `package-lock.json`,
`pnpm-lock.yaml`, or `yarn.lock` when that file exists, and `tsconfig.base.json`
for targets other than `deps`.

When `ASTER_SRV_URL` points at an aster-srv, a laptop or devbox reads that
cache after one `aster srv login`: it opens your browser, you sign in with
your company account and confirm, and Aster stores a read-only token under
`$XDG_CONFIG_HOME/aster` (else `~/.config/aster`) until it expires. Signed
out, Aster prints one line (`not signed in; run aster srv login`) and
continues with the local cache. Over SSH or on a devbox, where the browser
cannot reach the CLI, it prints a URL and you paste back a one-time code;
`aster srv logout` signs out everywhere. See
[Reading the cache from a laptop](docs/test-tracking.md#reading-the-cache-from-a-laptop).
The same sign-in reads the flaky, broken, cluster and quarantine data the
dashboard shows: `aster results flaky`, `aster results clusters`, `aster srv get <path>`
print JSON; `aster srv whoami` shows who you are signed in as ([details](docs/test-tracking.md#reading-the-dashboards-data)).

A hit restores declared `outputs` from the artifact cache and skips execution.
A target's output files are stored as one archive (a tar stream, zstd-compressed,
cut into 32 MB chunks), so a target with hundreds of files is one or a few
remote blobs, and a hit downloads the chunks in parallel and unpacks them in
one pass. Restore checks every file against the digest in the manifest and
does not fsync the files; a crash mid-restore is repaired by the next hit, which
rewrites any file whose digest is wrong. A corrupt or missing chunk is a miss and the target runs.
Entries written by an Aster that stored one blob per file are not read, and an
older Aster does not read these (the cache key changed), so the first run after
an upgrade rebuilds once.

With a remote cache, a run ends with `remote: H hits / M misses / U uploads`
and, when there was remote I/O, a `remote-io:` line: lookup requests, keys and
signed blob URLs with their time; how many keys the server left unresolved
and how many ran as misses because it never resolved them in its time budget
(a different thing from a key the cache lacks); bytes and time downloaded and
uploaded; and the time spent unpacking. `--json` carries the same counters
under `summary.remote_cache`.

`aster cache save` and `aster cache restore` store and fetch directories
through aster-srv: tool installs, package stores and incremental build trees,
which a target's outputs do not cover. They work like `actions/cache`. `restore`
tries `--key`, then the newest entry under each `--restore-key` prefix, and on
GitHub Actions writes `cache-hit`, `cache-primary-key` and `cache-matched-key`
to `$GITHUB_OUTPUT`. The set of `--path` values is part of an entry's identity.
A `--path` may be a glob (`src/*/_build/dev/dialyxir_*`); `*` stops at `/`.
aster-srv evicts the least recently used entries past
`ASTER_SRV_DIR_CACHE_MAX_BYTES` per repository (default 1 TiB).
A miss or a remote failure does not fail the step.

```bash
aster cache restore --key "pnpm-$HASH" --restore-key pnpm- --path ~/.pnpm-store
aster cache save --key "pnpm-$HASH" --path ~/.pnpm-store
```

`aster cache status` reads that store's per-project index. `--json` prints
`{"cache_dir","targets":[{"address","key","created_at","outputs","output_bytes","exit_code"}]}`;
human output prints the same fields as a table. `aster cache clear //proj`
drops that project's index (`ArtifactCache::invalidate_project`);
`aster cache clear //proj:target` drops one address. `aster cache clear`
marks every project index entry removed and touches nothing else. Blobs, manifests, and leftover
`*.tmp.*` files from a killed writer stay until `aster cache prune`. Prune
deletes `cas/` and `ac/` temp files older than one hour (the same grace as an
in-flight blob) and counts every remaining temp file in the size it enforces
and in `bytes remaining`. Reclaiming that disk is `aster cache prune`, not
`aster cache clear`. `.aster/cache/cache.json` is obsolete and unused. Clean
targets invalidate the project's cache after succeeding.

`aster init` adds `.aster/` to the workspace `.gitignore` when that directory
is not already ignored. The entry is appended; other lines are left unchanged.
Cache, logs, and other local state under `.aster/` stay out of Git. A workspace
created by an older `aster init` should add that line itself.

A target that passed only on a retry (see below) is not cached, so the next run
sees the flake again.

### Retrying failed tests

```console
aster --retry-failed test //api          # one retry
aster --retry-failed=2 --test-results=results.ndjson test //api
ASTER_RETRY_FAILED=1 aster test //api
```

When a test target fails and its captured results name the failing tests,
`--retry-failed[=N]` (default 1; `ASTER_RETRY_FAILED=N`) reruns only those
tests, up to N times, with the runner's own selection flags, and records every
attempt (`attempt` 1 is the original run, 2 the first retry). The target passes
when every failing test passes on a retry, nothing else fails and the retry
commands exit 0; it then reports `PASS //api:test (12.3s) — flaky: 2 tests
passed on retry`, `--json` lists them under `tests.flaky`, and GitHub Actions
gets a `::warning` annotation per flaky test. Otherwise the target fails with
the last attempt's failures.

Retries capture results even without `--test-results`; that flag alone decides
whether a results file is written.

A retry runs a few tests, so it switches coverage off the way a narrowed
`--related` run does (see "A narrowed run disables coverage" below): a suite's
coverage thresholds would otherwise fail a retry whose tests all pass. A
package script that turns coverage on keeps its flags and gets the runner's
off flag after them (`--coverage.enabled=false` for Vitest, `--coverage=false`
for Jest). The original run still enforces the thresholds.

A runner behind a program listed in `[affected.related] wrappers` (`mise exec
go -- bun test`, `scripts/with-rust-toolchain cargo test`) is captured and
retried too: Aster plans the report and the rerun on the command the wrapper
runs and writes the wrapper back in front.

A package script that chains commands (`pnpm test-ci` where `test-ci` is
`vitest run a && tsc --noEmit && vitest run b`) is run step by step, the steps
`--related` expands it into (through the scripts it calls, with `pnpm exec` or
`npm exec -c` and the wrapper in front of each). Every runner step has its own
report and the results of all steps are one report; `tsc`, `eslint` and other
steps run as written. A failing test is retried by rerunning only its step's
runner narrowed to that test, and the chain goes on after the step passes, as
`&&` would have; a step whose only failures are quarantined goes on the same
way. This holds for a full run too. A chain Aster cannot read (a `cd`, a
`pre`/`post` hook, a cycle, an operator other than `&&`, a launcher other than
`npm` or `pnpm`) or a runner step whose flags or config choose their own
reporters leaves the target uncaptured. If a runner step crashes before it
writes a report, the run's results are partial: the target fails and nothing is
excused.

A target whose results cannot be captured is never retried and cannot be quarantined; `aster check` reports it
as `uncaptured-test-results`.

`retry_setup` is a shell command run in the target's working directory before
each retry, such as a database reset. If it fails the retry is skipped and the
original failure stands.

```toml
[targets.test]
command = "mix test"
retry_setup = "mix ecto.reset"
```

| Runner | Retry selects |
| --- | --- |
| `mix test` | the failing test files (the report has no line), without `--partitions` or `MIX_TEST_PARTITION` |
| `go test` | `-run` per failing package, subtests anchored level by level (`^TestA$/^sub$`) |
| Vitest, Jest, `bun test` | the failing files and an escaped `-t` pattern |
| `pytest` | node ids, `file::Class::test` |
| `cargo test` | `-- --exact name`; needs `--no-fail-fast` in the command |
| `cargo nextest run` | `-E 'test(=name)'`; needs `--no-fail-fast`, plain Rust names |
| `node --test` | `--test-name-pattern` per test and the failing files, for a direct `node --test` or `tsx --test` command only |
| Gradle, Maven | not retried |

Nothing is retried when the report has no failing test (a crash, a compile
error), when the command was killed by a signal, when the command stops at its
first failure (`pytest -x`, `--bail`, `mix test --max-failures`, `go test
-failfast`), when a target runs several commands, or when the runner cannot
select single tests.

### Quarantining flaky tests

With test results captured (`--test-results` or `--retry-failed`), a failed
target reports `passed (quarantined: N)` when, after retries, its only
failures are quarantined tests, its results are complete and it exited with
its runner's "tests failed" code. Its dependents run, and each such failure
gets a `::warning` annotation. The list comes from aster-srv (tests proven
flaky in 2 runs within 7 days) and from `aster-quarantine.toml` at the
workspace root, whose entries need a reason and an expiry date:

```toml
[[test]]
name = "test creates an agent"
file = "test/platform/agents_test.exs"
reason = "DBConnection.OwnershipError under load; tracked in #4812"
expires = 2026-11-30
```

Adding `broken_on_main = true` at the top of the file also lets pull request
and merge queue runs fail a test that the default branch fails the same way,
until main passes it (see
[docs/test-tracking.md](docs/test-tracking.md#broken-on-main)).

`ASTER_QUARANTINE=off` turns it off. [Test tracking](docs/test-tracking.md)
covers capture per runner, uploading to aster-srv, the labels in the step
summary, and the quarantine rules in full.

## Affected projects

```console
aster affected test --base=main
aster affected test --base=main --dependents
aster affected test --base=main --related
aster affected test --dry-run
```

Aster compares `HEAD` with the merge base of `HEAD` and `--base`, then includes
uncommitted changes. CI must fetch enough history for the merge base to exist.

Only projects that define the target are selected. A target no project in the
workspace defines is an error (`no project defines target '<name>'`). When some
projects define it but none of the affected ones do, the run exits 0 and says
`No projects define target '<name>' among the affected projects`.

### Running only the affected files

```console
aster affected test --base=main --only-affected-files
aster affected test-ci --base=main --dependents --only-affected-files --dry-run
```

`--only-affected-files` narrows targets that declare the `files_list`
capability to each project's changed files. The requested target is narrowed,
and so is every target of the same project that it depends on, so a wrapper
such as `test-ci = { command = "true", depends_on = ["//self:test"] }` narrows
its `test` prerequisite. A `{files}` placeholder expands to the changed files
(after `files_glob`); otherwise the language plugin rewrites the command.

- A requested target with no relevant changed files is skipped; a narrowed
  prerequisite with none is reported as skipped while its wrapper still runs.
  A prerequisite whose plugin declines to narrow it runs in full.
- A project with no changed files of its own, selected only through
  `--dependents`, runs its targets in full (`{files}` expands to nothing).
  So does a project with changed files whose dependency also changed under
  `--dependents`: its own file list does not describe that change. Without
  `--dependents` it runs on its own changed files, like every other project
  in the run; `--related` runs the tests that reach the dependency's change.
- `--dry-run` prints the chosen commands and the reasoning under each target;
  `--json` adds them as `commands` and `selection`.

Rust test targets (the detected `test` target, or any target whose command is
`cargo test …` or `cargo nextest run …` and declares `files_list`) run only
the tests related to the change, the way `vitest related` follows importers:

- Aster walks each crate target from its root through `mod` declarations and
  builds a module graph from `crate::`, `super::`, `self::`, `use` aliases,
  glob imports and `macro_rules!` invocations. The related modules are the
  changed modules plus every module that transitively references one. A
  changed module that implements another module's type also marks that
  module changed.
- Library unit tests run filtered to the related module paths
  (`cargo test -p <crate> --lib -- a:: b::`). Tests in the crate root file
  run by exact name whenever any module is related. Integration tests,
  benches and examples run when they changed or reference a related module
  through the crate name; tests that run a binary (`CARGO_BIN_EXE_*`,
  assert_cmd's `cargo_bin`, escargot) run when any binary is related.
  Doctests all run when any module is related, unless the command uses
  `--all-targets`, which excludes them.
- `cargo nextest run` is narrowed the same way and renders the same
  `-p`, `--lib`, `--test` selections and `-- <filters>` (nextest accepts
  libtest's `--exact` and substring filters after `--`). nextest does not run
  doctests, so none are added. Narrowed commands get `--no-tests pass`, since
  nextest otherwise fails a filter that matches nothing; a command that sets
  `--no-tests` keeps its value. A command with `-E`/`--filterset`,
  `--archive-file`, `--rerun` or name filters already given runs as written.
- A non-Rust file maps to the sources whose string literals name it as a
  path (`include_str!("../fixtures/x.json")`, `"port/index.toml"`,
  `dir.join("fixtures")`). A file no source names runs the original command.
- Other workspace members that changed, or that depend on a changed member
  through a path dependency, run in full with `-p`.
- `Cargo.toml`, `Cargo.lock`, toolchain files, `.cargo/config*`, the build
  script, the library root and `.rs` files outside every target run the
  original command. So do commands that already pick test targets or filters,
  changes that relate most of the library, and any change that maps to no
  test. With files changed, the target is never skipped.

The analysis is textual. It over-approximates: libtest filters match
substrings, module granularity selects every test in a related module, and
any string that names a file by path counts as a use. It can miss
dependencies that never appear as a path:

- Trait use through generics only. A module that calls `T::method()` on a
  generic `T: Trait` is related to the trait's module but not to a module
  that only implements the trait for a concrete type the caller never names.
  Blanket impls (`impl<T: Bound> Trait for T`) and impls for imported types
  do mark the trait or type module changed.
- Files reached at run time without naming them: directory walks from a
  parent directory, or names built with `format!`.
- Code generated by procedural macros or `include!`d from files outside the
  module tree.

### Running only the tests a change reaches

```console
aster affected test --base=main --related
aster affected test-ci --base=main --related --dry-run
aster affected build --base=main --related
```

`--related` selects at the level of functions, types and modules instead of
projects, and needs no `files_list` capability, `{files}` placeholder or
wrapper script. Aster parses every Elixir, TypeScript/JavaScript, Go, Python
and Rust file in the workspace with tree-sitter, maps the diff's hunks onto
the definitions they touch, and follows references from those definitions to
the tests that reach them, across project boundaries.

- **Test commands run narrowed.** `mix test`, Vitest, Jest, Mocha,
  `bun test`, `node --test`, `go test` and `pytest` are recognised in the
  requested target and in the same-project targets it depends on, whether
  run directly (`pnpm exec vitest run`), through a package script that is
  only the runner, or through an `npm`/`pnpm` package script that chains
  commands (see "Package script chains" below). Elixir, JavaScript and Python run the selected test
  files (a package script gets them as `npm test -- <files>`, and as
  `pnpm test <files>`, `yarn test <files>`, `bun run test <files>`: pnpm,
  yarn and bun would pass a `--` on to the runner, and Vitest then ignores the
  file filters and runs everything); Go runs the selected packages with `-run '^(TestA|TestB)$'`. Go
  keeps only the test files `go list` builds under the command's build
  context (`-tags`, `-race`, `GOOS`, `GOFLAGS` and the like), so a package
  `go test ./...` would skip, such as one whose files all need a build tag
  the command does not set, is not named. If `go list` fails or the build
  context depends on shell expansion or hidden environment changes, the
  command runs as written. A
  command that already lists test files keeps the ones selected. A
  `{files}` placeholder receives the selected test files.
- **A narrowed run disables coverage.** Coverage thresholds measure a whole
  suite, so a run narrowed to a few files would fail a threshold the full run
  passes. A narrowed Vitest command loses its `--coverage` and `--coverage.*`
  arguments and gets `--coverage.enabled=false` (which also overrides
  `coverage.enabled: true` in the config file); Jest loses its coverage
  arguments and gets `--coverage=false`; `pytest` loses `--cov*` and gets
  `--no-cov` (only when the command used `--cov`, since the flag needs
  pytest-cov); `mix test` loses `--cover` and `--export-coverage`; `bun test`
  and `node --test` lose their coverage flags. A package script that turns
  coverage on in its body is read as a chain so the flag can be removed (an
  `npm`/`pnpm` script; other launchers run it as written). Coverage set only
  in `mix.exs` (`test_coverage`) or `go test -coverprofile` is not touched:
  Mix only measures with `--cover`, and a Go profile has no threshold.
- **Package script chains.** A target that runs an `npm` or `pnpm` script
  (`pnpm test-ci`, `npm run test:ci`) is read through `package.json`: the
  script body is split on `&&`, and a command that calls another script
  (`pnpm test:unit`) is replaced by that script's commands, to a depth of 8.
  Each command is then narrowed or kept:
  - A test runner command (Vitest, Jest, Mocha, `bun test`, `node --test`,
    `tsx --test`, `node --import tsx --test`) runs only the selected files it
    covers. A file list in the command (`tests/a.test.ts`) or a glob the shell
    would expand (`test/*.test.ts`) is replaced by the selected files it
    covers. A runner that covers none of the selected files is dropped.
  - Any other command (`tsc --noEmit`, `node gen.mjs --check`, a setup
    script) is kept as written.
  - When every runner is dropped, the target is skipped like any narrowed
    test target. Checks that are not tests therefore run only when a test in
    the same target runs; put them in `lint` or `build`, which are not
    narrowed.
  Each command becomes one command of the plan, run in order, and the target
  fails at the first failure, as `&&` does. Because the package script no
  longer wraps them, each command starts through `pnpm exec <command>` or
  `npm exec -c '<command>'`, which put `node_modules/.bin` on the path as the
  script did; `NAME=value` assignments stay in front. Vitest and Jest commands
  get `--passWithNoTests`, since a selected file that another config's
  `include` does not cover would otherwise fail the run. The target runs as
  written when the script itself uses another operator (`||`, `;`, `|`, a
  redirect), a `cd`, an interpreter running a script (`bash run.sh`), a
  `pre<script>` or `post<script>` hook, a launcher other than `npm` or
  `pnpm`, or when no runner in the chain can be narrowed. A called script
  that cannot be read the same way (it has a `cd`, a hook, or calls itself)
  stays a call (`pnpm run build`) and runs with its hooks. A single runner
  whose own arguments cannot be narrowed (`node --test dist/a.test.js`,
  where the file is built by an earlier step and does not exist yet) is kept
  as written and runs in full beside the runners that were narrowed. A script that is
  only the runner keeps its name (`pnpm test <files>`).
- **Wrapper programs in front of the runner.** A command such as
  `scripts/with-rust-toolchain cargo test` or
  `mise exec node@24 -- vitest run` starts with a program that is not a test
  runner, so Aster cannot tell what it runs. List such wrappers in the root
  `aster.toml`; the rest of the command is then narrowed and the wrapper
  written back in front of it unchanged:

  ```toml
  [affected.related]
  wrappers = [
    "scripts/with-rust-toolchain",             # everything after it is the command
    { program = "mise", until = "--" },        # the command starts after the first `--`
  ]
  ```

  A bare string names a program whose remaining arguments are the wrapped
  command (as with `env`). The table form adds `until`, a word that ends the
  wrapper's own arguments. A program matches by the exact word written in the
  command, by file name when the entry has no `/`, or, when the entry contains
  `/`, by resolving that word from the project directory and the entry from the
  workspace root (`../../scripts/wrap` in `libs/core` matches `scripts/wrap`).
  Leading `NAME=value`
  assignments stay in front. Without an entry the command runs as written;
  Aster does not guess which programs are wrappers. Wrappers apply to
  `--related`, not to `--only-affected-files`. They also apply to test result
  capture, `--retry-failed` and quarantine: `mise exec go -- bun test` gets
  its JUnit flags after `bun test`, and a retry reruns `mise exec go -- bun
  test <failing files> -t <name>`, with the wrapper in front and the console
  output unchanged. Without the entry the runner is hidden and the target
  records no tests (`uncaptured-test-results` reports it).
- **Shard and wrapper projects follow the project whose tests they run.**
  A shell one-liner that ends in a test command is narrowed in place, in
  the directory it changes into:

  ```toml
  # core-test-shard-1/aster.toml
  depends_on = ["//core"]

  [targets.test-ci]
  command = "bash -c 'cd ../core && MIX_TEST_PARTITION=1 exec mix test --partitions 2'"
  ```

  runs `… exec mix test --partitions 2 test/a_test.exs test/b_test.exs`
  with the tests selected in `//core`, so each shard takes its slice of the
  selection; `vitest --shard=1/2` works the same way. A `mix test` shard
  whose partition gets none of the selected files is skipped: partition 3
  of two files is empty, and Mix fails on paths that match nothing.
  **A small selection runs in fewer shards.** Every shard that starts
  pays a cold boot (checkout, dependencies, compile, database) before its
  first test, which a handful of files does not repay. A `mix test
  --partitions N` selection of F files runs in K = ceil(F /
  `pack_shards_up_to`) shards (default 200, `0` turns packing off), at
  most N. Shards 1 to K deal the files out with `--partitions K`; shards
  K+1 to N are skipped. With K = 1, shard 1 runs every file with
  `--partitions` removed. `MIX_TEST_PARTITION` stays, for per-partition
  database names. The limit counts files, not time: 200 is below what one
  shard carries in a full run of a suite big enough to need sharding (about
  1,300 files over 4 shards), so a packed shard is never the slowest lane of
  a full run. `--all` and projects that run in full are unchanged.
  `vitest --shard` is not packed.

  ```toml
  [affected.related]
  pack_shards_up_to = 200
  ```

  Everything before the
  final command is kept, which must be a plain command after an optional
  `cd <dir> &&`. Test targets the requested target depends on in other
  projects are narrowed too, each to its own project's selection, so a
  `command = "true"` wrapper over `//core:smoke` runs only the smoke tests
  that reach the change. A shard is skipped when none do, runs as written
  when the sharded project runs in full, and runs in full when its own
  files change.
- **Projects the change does not reach are skipped.** `--related` replaces
  `--dependents`: a dependent runs only when one of its definitions refers
  to something that changed, and then only the tests that do. For targets
  that are not test commands (`build`, `lint`), the project runs as written
  when the change reaches it and is skipped otherwise.
- **Comments, documentation and blank lines select nothing.** The one exception
  is an `aster:` annotation comment (see
  [Correcting which paths a test reads](#correcting-which-paths-a-test-reads)).
- `--dry-run` prints, under each target, the narrowed command and the
  reference chain from each selected test file back to the changed line.
- **Parsed files are cached.** The facts Aster extracts from each source file
  are stored under `<cache dir>/related-facts/` (`.aster/cache` by default;
  `ASTER_CACHE_DIR` and `--cache-dir` apply), keyed by the file's path and
  content hash and by the Aster build, so a warm run parses only files that
  changed since the last one. Entries are written atomically, safe for
  concurrent Aster processes, and entries for files that no longer exist are
  deleted at the end of a run. `--no-cache` skips the cache. `--verbose`
  reports how many files were reused.

How a change is followed:

- A changed line inside a function, method, type, constant or test marks
  that definition. A changed import or `alias` line marks the definitions
  that use what it brings in. Any other line outside a definition (module
  attributes, `use`, top-level statements, side-effect imports) marks the
  whole file. Removed lines are read against the old file, so deleting a
  function selects the tests that still call it.
- A definition is affected when it mentions an affected name and uses the
  file that defines it: an import binding (re-exports and `tsconfig` paths
  followed), an Elixir module name after `alias`, a Go package qualifier, a
  Python import. `conftest.py` applies to the tests beneath it.
- In Elixir a call names its module, so `Orders.changeset/2` and
  `Users.changeset/2` are told apart: a definition refers to a changed
  function when it calls it through that module, calls it unqualified from
  the same file or a file that imports it, or holds its name as an atom
  (`apply/3`, `{Module, :function, args}`). A module that only appears in a
  function head's parameter patterns is matched against, not used.
- A route declaration (a module-level call given a path and a module, such
  as `get "/orders/:id", OrderController, :show`, nested in
  `scope "/api" do … end`) is reached by request, not by name. When its
  controller is affected, the definitions that hold a matching path literal
  are affected: `"/api/orders/#{id}"` and `~p"/api/orders/#{id}"` match, and
  so does a shorter base such as `"/api/orders"` that code may extend. If no
  code names a route's path, everything that goes through the router is
  affected instead.
- A public function of an Elixir `defimpl` for a protocol the workspace
  declares is reached by calls to the protocol's function of the same name
  (`Protocol.fun(x)`, `&Protocol.fun/1`, `apply(Protocol, :fun, args)`) and
  by calls to the implementation module (`Protocol.Type.fun(x)`). Code that
  only names the type (`%Type{}`, `Type.t()`) does not reach it. A private
  function of the implementation is reached through the functions that call
  it. An implementation of a protocol from outside the workspace
  (`String.Chars`, `Jason.Encoder`), or one that nothing calls through its
  protocol, is reached by every user of the type, as before.
- Methods, and functions of an Elixir `defimpl`, are reached through a
  value, so their callers need not import their file. They are matched by
  name, against member accesses (`value.name`) in the changed project and
  the projects downstream of it, with these exceptions:
  - A member of a literal, of a built-in global (`Promise.resolve`), or of
    something imported from outside the workspace (`path.join`) is not a
    method of anything the workspace declares.
  - In Go, `pkg.Name` is that package's `Name` and nothing else, and a
    variable the function declares with a struct type of its own package
    (`w *Worker`, `w := Worker{}`) calls that type's methods or those of the
    types it embeds.
  - `this.name` and `self.name` call the enclosing class's method, or one
    from a class it extends or that extends it. A base class that cannot be
    named (a mixin call) leaves the call open.
- In Go, TypeScript, JavaScript, Python and Rust, code runs only once
  something imports its file (in Rust: once a module refers to another). A test is therefore selected only when every definition
  on some chain from the change to the test is in a file the test's own
  imports lead to. A test whose imports cannot all be followed (a computed
  `import(name)`, an import of workspace code that resolves to no file) is
  taken to load anything. This does not apply to Elixir, where the whole
  application is loaded.
- Rust is read with its types:
  - Tests written beside the code they test (`#[cfg(test)] mod tests`) are
    test code though their file is not a test file. A selected test runs by
    its full path with `--exact`; a file selected as a whole, and tests a
    macro defines, run by their module's path. Doctests are not analysed
    and run whenever the original command would run them.
  - `value.name(…)` is a method call; `value.name` reads a field and calls
    nothing. `Type::name` and `Self::name` are that type's.
  - A value's type is taken from where it is written: a parameter, a
    `let` with a type, a struct field, a struct literal, or the declared
    return type of the call that made it (`let s = Arc::new(Store::new())`
    is a `Store`). A method call on such a value reaches only that type's
    methods and those of the traits it implements; a type from outside the
    workspace has none.
  - Where the type is not written, the call is matched by name, but only
    from definitions that could hold such a value: the method's type, or
    the trait it is called through, must be reachable from the types the
    caller mentions and the signatures of what it calls.
  - A method of a trait the workspace does not declare (`Display::fmt`,
    `Drop::drop`, `From::from`) is called by formatting, operators and
    conversions that name nothing. A change to one reaches every
    definition that uses the type's file.
  - A path is followed through re-exports: with `pub use parts::*` in the
    crate root, `crate::ports::Runner` is the `Runner` of `parts::ports`.
    A trait reached that way is one the workspace declares.
  - A `macro_rules!` macro is found by its name wherever it is used.
  - A test that runs the package's binary (`CARGO_BIN_EXE_*`, `assert_cmd`)
    runs for any change to the package's sources.
  - `Cargo.toml`, `Cargo.lock`, `build.rs`, the toolchain file and
    `.cargo/` configuration run the project in full.
- A file the test runner loads before every test (one a `vitest.*`,
  `jest.config.*` or `playwright.config.*` file names, such as
  `setupFiles`) is no test's import. A change that reaches one runs the
  project in full.
- A definition nothing names is assumed to be called another way: a
  callback (`handle_call`, `mount`, anything marked `@impl`), a macro, a
  route. It affects every definition that uses its file.
  - Exception, Elixir: a function that is not the edit itself, that nothing
    names, in a file with no `use`, `@behaviour`, `@impl`, `@derive`,
    `defimpl` or `defprotocol`, affects nothing. The file registers no
    callback and expands no macro, so no test can run the function; a
    call through a name built at run time (`apply(m, :"set_#{x}", [])`) is
    not followed. A `use` of `Bitwise`, or of a module listed in
    `[affected.related] inert_uses` (or a pack's), does not count as such a
    registration. An edit to the function itself still affects every
    definition that uses its file.
- An Elixir message clause (`handle_call`, `handle_cast`, `handle_info`,
  `handle_continue`, a channel's `handle_in`, a state machine's
  `handle_event/4`) whose message pattern starts with a literal
  (`{:tag, ...}`, `:tag`, `"event"`) is reached only by definitions that may
  send that tag: `GenServer.call/cast`, `:gen_statem` calls, `send/2`,
  `Process.send_after`, `:timer.send_after`, `Phoenix.PubSub.broadcast`, a
  channel test's `push/3`, and `{:continue, tag}` or `{:next_event, ...}`
  return values. A sender whose message is not a literal, or that
  broadcasts, may send any tag, and so may a call to `apply` with a computed
  function or `GenServer.multi_call`. A user of the module
  with no send of its own is reached through the functions it calls, unless
  it hands the module to a function (`Wrapper.deliver(Module, msg)`,
  `GenServer.stop(Module)`, `Module |> wrapper(msg)`), imports it, or calls a
  function it does not define (a macro). Naming the module in a struct, a
  list or a child specification, or starting it, is not sending to it: a
  one-clause edit no longer reaches the supervisor that starts the process. A clause that matches
  any message, a system message (`:DOWN`, `:EXIT`, `:timeout`, sockets), and
  a state-function state machine or LiveView callback keep the rule above:
  every definition that uses its file.
- An Elixir `init`, `terminate`, `code_change`, `start_link`, `start` or
  `child_spec`, and a `handle_call`, `handle_cast`, `handle_info` or
  `handle_continue` clause that matches any message, run once a process of
  the module is started. They are reached by the definitions that may start
  one: a definition of the module that calls a `start`, `start_link`,
  `start_child`, `start_supervised` or `child_spec` of `GenServer`,
  `Supervisor`, `DynamicSupervisor`, `Task.Supervisor`, `Agent` or
  `:gen_server`; and a user that names the module other than as the
  receiver of a call (a child specification, `{Module, arg}`, a registered
  name), imports it, calls one of those start functions or a function it
  does not define, or does not call it at all. A catch-all message clause is
  also reached by whatever sends any message. A user whose only calls are to
  functions the module defines is reached through those functions, as for a
  message clause above. Other callbacks (`mount`, `render`, `call`,
  `handle_in`, `handle_event/4`) still affect every definition that uses
  their file.
- **Dispatch rules** say which calls run a framework's callback, in place of
  every user of its module. A rule names a behaviour (an Elixir module the
  callback's module `use`s or names in `@behaviour`, or a Rust trait it
  implements), the callbacks it covers, and two kinds of call:
  - `callers` run the callback of the module they are handed. A definition
    that uses the module and makes one of these calls reaches the callback.
  - `runners` run the callback of any module the rule covers. A definition
    that makes one reaches every covered callback in its own project and
    the projects downstream. So does a `callers` call that names no module:
    a helper handed the worker by its caller, or `perform_job(@worker, args)`.

  A bare name (`perform_job`) matches the function however it is
  qualified; `Oban.drain_queue` matches only that module's. A call to the
  callback by its own name still reaches it. A rule is checked before the
  message and lifecycle rules above.
- **Framework rules** in `[affected.related]` hold what aster cannot see in
  a library's code. Aster's own code knows the language (OTP callbacks,
  `@behaviour`, `@derive`, ExUnit's `@tag`), not any library:
  - `dispatch`: the rules above.
  - `inert_uses`: modules whose `use` calls nothing of the module that uses
    it (a schema or verification DSL); see the dead-code exception above.
  - `compile_attributes`: module attributes a library's macro reads at
    compile time (`primary_key`, without `@`). A change to one counts as
    code of its module's body, even where the module's own code reads it.
  - `packs`: built-in sets of these same keys, one per framework, shipped
    as TOML files (`src/related/packs/`). Adding one needs no code.
  - Upgrading: aster up to 0.33 treated `use Ecto.Schema`, `use Protobuf`
    and `use ExVerify` as inert, and Ecto's schema attributes as compile
    attributes, with no config. To keep that selection, set
    `packs = ["ecto", "protobuf"]` and `inert_uses = ["ExVerify"]`. Without
    them, selection is wider, never narrower.

    | Pack | Holds |
    |---|---|
    | `oban` | dispatch for `Oban.Worker`'s `perform`, `timeout` and `backoff`: `perform_job` as a caller; `drain_queue`, `drain_jobs`, `run_jobs` and `with_testing_mode` as runners. Assumes tests run Oban with `testing: :manual`; with `testing: :inline`, leave it off. |
    | `ecto` | `Ecto.Schema` as an inert use; `primary_key`, `foreign_key_type`, `schema_prefix`, `timestamps_opts` and `field_source_mapper` as compile attributes. |
    | `protobuf` | `Protobuf` as an inert use. |

  ```toml
  [affected.related]
  packs = ["oban", "ecto"]
  inert_uses = ["MyApp.Verify"]

  [[affected.related.dispatch]]
  behaviour = "MyApp.Handler"
  callbacks = ["handle"]
  callers = ["MyApp.Dispatcher.run"]
  runners = ["MyApp.Dispatcher.flush"]
  ```
- **Boundaries** stop the walk at a hub: a registry, an allowlist, or a
  process most code goes through, whose callers reach most of the workspace.
  Past a boundary the walk marks only test code (test files and test
  support such as `test/support`): the tests that use the hub directly.
  The boundary's own file is walked as usual, and a change elsewhere that
  reaches the hub stops there too. Each boundary needs a `reason` that says
  which tests still cover it. A boundary trades coverage for speed on
  purpose: code that uses the hub indirectly is no longer selected, so keep
  full runs (on `main`, say) to catch what it hides. `aster check` reports a
  boundary whose files match nothing (`bad-related-rule`). To find
  candidates, `aster graph --source --commit <range> --hubs 10` lists the
  files the most reached tests go through.

  ```toml
  [[affected.related.boundary]]
  files = ["src/elixir/core/lib/events/event_series/dims.ex"]
  reason = "dims_test.exs checks every allowlist entry"
  ```
- **Reads rules** select tests that reach code only at run time: through a
  process, a registry looked up by name, or a hub that a boundary cuts. No
  reference leads from the changed code to such a test, so the walk cannot
  find it. A rule gives every file that `files` matches the `paths` it reads,
  as an [`aster: reads`](#correcting-which-paths-a-test-reads) comment in the file's
  top-level code would: a changed file that a path covers selects the file.
  `paths` takes what the comment takes (files, directories, globs). One rule
  for a directory of tests replaces a comment in each file, and covers the
  tests added there later. Each rule needs a `reason` that says why no
  reference shows the read; `--explain` prints it beside the selected file. `aster check` reports a `files` glob that matches
  no source file and a path that matches nothing (`bad-related-rule`).

  ```toml
  [[affected.related.reads]]
  files = ["services/web/test/tools/**"]
  paths = ["src/core/lib/tools/**", "src/core/lib/tools.ex"]
  reason = "tool journeys run tools through the registry, which is a boundary"
  ```
- An Elixir module that shares its file (a nested `defmodule`, or one of
  several modules at the top of a file) keeps the code of its body (`use`,
  `defstruct`, other calls outside its functions) apart from the
  file's. A change there affects the module's own definitions and the
  definitions that name the module, not every definition of the file and
  every user of it. A module alone in its file keeps the rule for code
  outside every definition.
- An Elixir module attribute (`@registry %{search: SearchTool}`) is a
  definition of its own. A change to it, or to a module it names, affects
  the functions that read `@registry`, not every function of the file. An
  attribute nothing in the file reads is read by a macro at compile time,
  and so are `@before_compile`, `@derive`, `@tag` and the other attributes
  the compiler or ExUnit reads, and a library's `compile_attributes`: they
  count as code of the module's body.
- In an Elixir module that marks any function `@impl`, a function counts as
  a callback only when it is marked: the compiler warns about a callback
  without `@impl` there. A public `handle_event/3` that other code calls by
  name is then an ordinary function. The mark covers every clause of the
  function. `start_link`, `start`, `child_spec`, `__using__` and the
  compile hooks are called by convention and keep counting as callbacks.
- A module name that more than one project defines (two `Shop.Fixtures`)
  resolves, for a file, to the copy in its own project; failing that, to the
  copy in a project it depends on. The copy in a project it does not depend
  on is not in its program. If no copy is reachable as declared, every copy
  is kept, since dependencies may be undeclared.
- Elixir code that lists modules at run time
  (`:application.get_key(app, :modules)`, `Application.spec(app, :modules)`,
  `:code.all_loaded()`) can call into any of them, so it is affected by
  source changes in its own project and in the projects that one depends
  on. What it finds changes only when a module is added or removed, when
  code outside a module's functions or a macro changes (where `use` and
  macros generate functions), or when a function changes whose name the
  file holds as an atom or calls on a value
  (`function_exported?(mod, :public_id_prefix, 0)`, `mod.__log_name__()`),
  or which had that name before the change (a rename). An edit to the body
  of any other function does not reach it. A file that
  calls `apply` or reads a module's list of functions (`__info__(:functions)`)
  may look for any name, and keeps the wider rule.
- A file that is not source maps to the definitions whose string literals
  name it (by path where the path resolves, by bare file name within its own
  project), to the Go declaration that embeds it (`//go:embed`), to the Go
  tests beside its `testdata/`, or to the test that owns its
  `__snapshots__` file. Prose (`.md`, `.txt`, …) that nothing names selects
  nothing. A source file read as data by code in another language is found
  the same way.
- A source file is also data to a test in its own language that names its
  path without loading it (`readFileSync("../money/src/format.ts")`): any
  change to the file, a comment included, affects the test. The path is
  read from the workspace root or the test's project root, or from the
  test's directory when it is written relative. What `import`, `require`
  and a module mock name is loaded, and followed by reference as before.
- A directory a test names by path the same way maps every file beneath it
  to the test, documents (`.md`, `.rst`, …) excepted, unless the directory
  holds a whole project. The project that owns such a file still runs in
  full when none of its own code names the file.
- Both rules read paths in tests only: a test runs in the workspace, and
  other code names paths where it is deployed.
- Tests in projects that never declared a dependency on the changed project
  are found too, when they refer to what changed. Such a project runs only
  those tests.

Where the source graph cannot see, Aster runs more:

- Manifests, lockfiles and tool configuration (`package.json`,
  `tsconfig*.json`, `vitest.config.*`, `mix.exs`, `config/*.exs`,
  `test/test_helper.exs`, `go.mod`, `pyproject.toml`, `aster.toml`, …) run
  their project in full, and every project downstream of it. A
  workspace-level lockfile does the same for every project beneath it.
- A project runs in full when a non-source file nothing names changed, or
  when the project imports Python modules by computed name. A changed source
  file that reaches no test selects nothing for its project: the walk
  followed every reference, so no test can observe it.
- Inside the set `--dependents` would select, a project runs in full when
  it depends on an affected project in another language, on one Aster does
  not analyse (Ruby, JVM), or on one it never imports from: such a
  dependency is on a built artifact or a binary, which the source graph
  cannot follow. A project that says which of its sources
  use such a dependency runs only those and the tests that reach them (see
  below).
- A dependency in another language is followed by source after all when
  every test of the dependent is in that language and builds on the
  dependency's code: an Elixir test kept in a project marked by a
  `package.json`, say, and run from the dependency's directory. The
  project then runs only when the change reaches one of its tests. A test
  in a second language, a `[consumes]` entry, or a path into the dependency
  means it is also used some other way, and the rule above applies.
- A project's runner cannot name a test in another language. When one is
  selected in a project the change's dependents include, the project's
  targets run as written.
- A command Aster cannot read as a test runner runs as written: a script
  file, a one-liner whose last command is piped, uses a variable or sits in
  a block, a command that lists test files outside its project, or a
  selection too long for one command line.

#### Seeing the source graph of a change

`aster graph --source` prints what `--related` works from: each definition a
change touches and, beneath it, the definitions that use it, down to the
tests.

```console
aster graph --source                              # uncommitted changes
aster graph --source --commit origin/main...HEAD  # a branch
aster graph --source --commit HEAD~3..HEAD        # a range
aster graph --source --commit HEAD~1              # working tree against a ref
aster graph --source --dir services/api --ext ts,tsx
aster --json graph --source --commit main..HEAD   # nodes and edges
```

`--commit` reads its value as `git diff` does. `--dir` and `--ext` limit which
changed files are considered. Each definition appears once, under the one it
was first reached through, so the output is a tree over the graph rather
than every edge. Projects that run in full for a reason the graph cannot show
are listed after it. Files the change does not touch are read from the
working tree, so check out the head of a range for an exact answer.

#### Describing a change for other tools

`aster analyze change` prints, as one JSON document (`aster-change-v1`), what
the `--related` extractors and resolvers read from two revisions: each
file's definitions, what they reference, and the first-party files each one
draws on. Tools that measure a change (new import cycles, calls into existing
code, exports nothing uses) read it instead of parsing the code themselves.
The code is only parsed, never built or run, and no `aster.toml` is needed.

```console
aster analyze change --base origin/main --head HEAD             # two git revisions
aster analyze change --base-tree ./before --head-tree ./after   # two plain directories
aster analyze change --base main --head HEAD --path src/ts/app  # report one directory
```

Both forms give the same bytes for the same files. Every file under a tree
except `.git` is read: `.gitignore`, `.ignore`, git's exclude files and
directory names such as `vendor` or `node_modules` hide nothing, so give
`--base-tree` and `--head-tree` only the files of the revision. The revision
form writes each revision's blobs as stored (`git ls-tree` and
`git cat-file --batch`), so no filter driver, `ident`, line-ending or
`export-ignore` attribute applies and nothing in the repository's
configuration runs. Both forms leave out symbolic links; the revision form
also leaves out submodules. `--path` limits which files are reported;
specifiers still resolve against the whole tree. The document holds:

- `revisions.base` and `revisions.head`, by file: `family`, `test_file`,
  `parse_error`, `error_lines` (the parser's error and missing nodes),
  `dynamic` and `open_loads` (it loads code by a computed name, such as
  `import(name)`, so its edges are incomplete),
  `imports` (local names, specifiers, resolved `targets`), `reexports`, `top`
  (the code outside every definition) and `defs`. Each definition has its
  `name`, `kind`, `lines`, `owner`, `refs`, `members`, `uses`, `loaded`,
  module-qualified `calls` with their resolved targets, the Elixir `module`
  it is in, a `hash` of the tokens on its lines (comments left out; in
  Python, with each line's indentation), and `uncertain` when an error span
  overlaps it. Definitions that share a line share that line's tokens. A
  file too large to parse or not UTF-8 is `opaque`: no definitions, and
  `top.hash` is the hash of its bytes.
- `edges.base` and `edges.head`: `resolved` file edges, each `import`,
  `reexport`, `load` (a literal `import()`, `require()` or module mock),
  `call` (a module-qualified call), `module` (a Rust `mod name;`) or `path`
  (a JavaScript string literal that names the file, such as a script a test
  spawns: not an import), and
  `unresolved` specifiers, with `internal` set when the specifier names
  workspace code the tree lacks. Edges only lead to paths inside the tree.
  A Go package's edges point at its directory.
- `diff`: per changed file, `status` and the definitions added, removed and
  changed (by hash, keyed `owner.name` or `Module.name`, `#n` for repeats),
  `top_changed`, and
  the edges added and removed.
- `tool`: the Aster version and the tree-sitter grammar versions.

A file with a syntax error is read from the tree the parser recovered, as
`--related` reads it, so its definitions are still listed. For example, after
a change that makes `b.ts` import `a.ts` while `a.ts` already imports `b.ts`:

```json
{"diff": {"edges_added": [{"from": "src/b.ts", "to": "src/a.ts", "kind": "import"}],
          "files": {"src/b.ts": {"status": "modified", "defs_added": ["again"],
                                 "defs_removed": [], "defs_changed": [], "top_changed": true}}}}
```

#### Seeing why a project, lane or test is selected

`--explain` on `aster affected` says which rule selected each project and, for
the tests the source graph reaches, how the change gets to them. It implies
`--dry-run`.

```console
aster affected test-ci --base=main --related --explain --lane services-platform
aster --json affected test-ci --base=main --related --explain
aster affected test-ci --base=main --related --matrix --explain   # rows gain `explain`
aster affected test-ci --base=main --related --explain --explain-limit 0   # every test
```

```text
  //shop:test  (affected)
    why selected:
      - owns 1 changed file: shop/lib/shop/pricing.ex
      - the source graph reaches 1 test file from the change
      shop/test/shop/cart_test.exs (1 test(s), 2 hops)
        0. sum (shop/lib/shop/pricing.ex:2)  changed: shop/lib/shop/pricing.ex:2 changed
        1. total (shop/lib/shop/cart.ex:4)  <- refers to `sum`
        2. total (shop/test/shop/cart_test.exs:5)  <- refers to `total`
```

- **Projects.** The reasons are the rules that select a project: it owns
  changed files, a changed file is a declared input of the target, it depends
  on a project that does (the dependency path is shown), it runs in full and
  why, or it runs the tests of another selected project.
- **Tests.** Under `--related` each selected test file carries the shortest
  chain of graph edges from a changed definition (hop 0, with what changed) to
  the test. Every later hop says how the hop before it reaches it:
  ``refers to `name` ``, ``calls the method `name` ``, `names the module as data
  (a list, map, struct or argument), not a call`, `uses the module, and
  nothing names what changed, so every user is reached` (a framework
  callback, macro or unnamed function reaches every user of its module or
  file), `may send the message ...`, `may start a process of this module`,
  `holds a path literal that requests route ...`, `loads the module
  dynamically`, and `code outside any definition may run in each of its
  file's definitions`. The chains come from the walk that selects the tests,
  so they cover every language `--related` reads.
- **A module named as data stays a dependency.** A definition that lists a
  module in a map, list or argument (a registry of handlers) is reached when
  that module has a callback or function nothing names, because the value it
  returns may be dispatched on at run time (`module.run(...)`, `apply(module,
  :init, args)`) by a caller the source graph cannot tie to the module. The
  chain labels such hops ``names the module as data``. Dropping them would
  miss those callers, so `--related` keeps them; the label is how to see when
  a registry is what widens a selection.
- **Output.** In text the explanation follows each requested target. In
  JSON it is `explain` on that target (`project`, `reasons`,
  `selected_tests`, `tests[]` with `file`, `whole`, `names` and `chain[]` of
  `node`, `file`, `line`, `edge`). With `--matrix` each lane row has `explain`:
  one entry per project of the lane. Without `--explain` no output changes.
- **Size.** Chains are listed for the `--explain-limit` shortest-chain test
  files per project (20 by default, `0` for all); `selected_tests` always
  counts every one. Recording the chains costs memory proportional to the
  edges the walk visits, so it is off unless the flag is given.
- **Stored plans.** `--plan-out` does not store the explanation.

`aster graph --source` shows the same edge label after each definition
(`edge` in its JSON).

### Dependencies that are built or run, not imported

A project can depend on another one it never imports: its tests launch the
other project's binary, read its configs, or run its built bundle. Aster
cannot see which tests do, so it runs the dependent in full. `[consumes]` in
the dependent's `aster.toml` says which of its sources use the dependency,
and only those run:

```toml
# platform/aster.toml
depends_on = ["//services/gateway:build"]

[consumes."//services/gateway"]
infer = true                                # definitions that name a path in the gateway
files = ["test/support/gateway_harness.ex"] # sources that use it without naming a path
```

- **The key is a project the file lists in `depends_on`.** At least one of
  `infer` and `files` is required.
- **`infer = true`** counts every definition whose string literals name a
  path inside the dependency's directory: `Path.expand("../../gateway", __DIR__)`,
  `"services/gateway/configs/a.yaml"`, `"//services/gateway"`. A relative
  path is resolved against the file and against the project directory.
  Paths inside nested projects belong to those projects. A counted
  definition is selected only when a changed file (a deleted file, or the
  old path of a rename, included) equals or lies beneath a path it names, as
  with `aster: reads`: a definition naming `services/gateway/configs` runs
  for a change under `configs/`, not for one in `internal/`, while one
  naming `services/gateway` runs for any change in the gateway. A change
  that only reaches the dependency through its own dependencies has no file
  to compare, so every counted definition is selected.
- **`files`** lists sources as globs relative to the project (`//` starts at
  the workspace root). A pattern that matches no source file voids the
  entry. An empty list states that no source of the project uses the
  dependency, so a change to it never selects the project. A listed source
  is selected by any change in the dependency, since it names no path.
- **Each counted definition selects the tests that reach it** through the
  project's own source graph: a helper that names the gateway selects the
  tests that use the helper. The tests that run, and the project's shards,
  are narrowed as for any other selection, and what the counted definitions
  affect reaches the project's own dependents the same way. Code under
  `test/`, `tests/`, `spec/` and `__tests__/` supports tests and does not
  change what the project provides to its dependents.
- **`--dry-run` says why.** Each selected test names the path or
  declaration that counted and the dependency that changed. A project that
  still runs in full says whether the entry was missing, matched nothing,
  or reached no test; without an entry it counts how many definitions name
  the dependency.

`infer` is opt-in because a path in a string is evidence of use, not proof
of all use. It cannot see paths assembled from pieces
(`Path.join(root, "services", "gateway")`), taken from environment
variables or configuration, written in files that are not source (shell
scripts, JSON), or kept in a helper of a project the dependent does not
contain. It also reads only the path a definition names: a test that runs a
dependency's package by naming a subdirectory but loads sibling directories
through imports is not selected by changes to those siblings. List such
sources in `files`, or add `aster: reads` for the wider path. A dependency with no entry, or with
no definition that names it, runs the dependent in full.

The analysis is syntactic and resolves names, not types, so it mostly errs
towards running too much: any definition that uses a file and mentions a
changed name counts as a caller. It can miss a dependency that leaves no
name in the source: a function invoked through a name built at run time
(`apply(mod, String.to_atom(…))`, `getattr`, `obj[name]()`) when the
function has other, named callers; a file read from a path assembled at run
time; code produced by a generator that is not checked in. A test that reaches a route only through a path assembled
at run time is not selected for that route when other code does name the
path.

Workspace-relative files can be excluded from affected analysis in the root
`aster.toml`:

```toml
[affected]
ignore = [".agents/**", "docs/generated/**"]
```

Paths under `.aster/` are ignored by change detection even when they are not gitignored.

The root-level `ignore` list separately controls project discovery.
Discovery always skips `.git` and `node_modules`, even when they are not listed
in `.gitignore`. Other directories, including `dist/`, `build/`, `target/`, and
`vendor/`, are discovered unless `.gitignore` or this `ignore` list excludes
them. Watch mode's built-in ignores do not apply to discovery.

### Tests that read another project's files

A project's tests can read files that a project depending on it owns:
the gateway's configs are checked by a Platform test, and Platform depends
on the gateway. Making the gateway's `test-ci` depend on that test would
run it on every gateway change, but the edge points backwards: the two
projects now depend on each other, and a Platform change selects the
gateway's lane too. `selected_by` states the relation without the edge:

```toml
# platform/aster.toml
depends_on = ["//services/gateway"]

[targets.gateway-reads]
command = "mix test test/gateway_configs_test.exs"
selected_by = ["//services/gateway:test-ci"]
```

- **When `//services/gateway:test-ci` runs, `gateway-reads` runs too**, with
  its own dependencies, in the same run and lane: under `aster affected`
  (with or without `--related`, `--dependents` or `--lane`) and under
  `aster run`. `--dry-run` notes `selected_by: joins the run of …` on it.
- **It is not a dependency.** Neither target waits for the other, no project
  becomes a dependent of the other, `aster graph` lists it apart from the
  edges (`selected_by` in `--json`), and it closes no cycle.
- **Each entry names a target**, `//path:target` (`//self:target` for one of
  the project's own). A project alone is rejected: joining every target of
  it would run tests on a lint. A target that does not exist is an error
  like a missing dependency, except outside a git sparse checkout's cone.
- **Under `--related`** the joining target is narrowed as if the target it
  joins depended on it: to the tests the change reaches in its project, or
  skipped when none does.

### How a path literal names a file

A string literal names a changed file in two ways:

1. **It resolves to it.** A literal with two or more components resolves from
   the workspace root, from the project directory, and, when it starts with
   `./` or `../`, from the directory of the file that holds it. The literal
   names the file when one of those paths is the file. A project or the
   workspace root is the base wherever the code runs, so this holds across
   projects and languages (`"../ledger/lib/billing.ex"`).
2. **It is a suffix of the file's path** (`"lib/billing.ex"` for
   `ledger/lib/billing.ex`), for code that runs from a directory the analysis
   cannot see. Aster counts this only when the file is in the literal's own
   project, in a project that project depends on (directly or through other
   projects), or in no project. A suffix that would reach into an unrelated
   project is not a reference: a Rust test whose fixture string is
   `"lib/billing.ex"` is not selected when another project's `lib/billing.ex`
   changes.

Neither rule inspects the surrounding syntax, so fixture JSON, `json!` and
temporary-repo builders need no special case. A project that really reads a
sibling's files without depending on it names them by path (rule 1) or
declares them with `aster: reads` below.

### Correcting which paths a test reads

`--related` treats a string literal in a test as the test reading a path when
it resolves to a file or directory of the workspace (from the workspace root,
the file's directory or the project directory). It never looks at what the
code does with the literal, so two things go wrong:

- **A path that is written, not read.** A test that creates a fixture at
  `Path.join(tmp, "config/app.yaml")` is selected whenever the repository's
  own `config/app.yaml` changes, though it never reads it.
- **A path that is read but invisible.** A path built from pieces
  (`join(root, "config", name)`) or taken from the environment names nothing
  the analysis can see.

Two comments correct this. They work in any language Aster analyses; the
comment syntax is the language's own (`#`, `//`, `/* */`), and the directive
must start the comment text:

```text
aster: not-a-read
aster: reads <path> [<path>...]
```

Anything after ` -- ` in the comment is a free-form reason and is ignored.

**`aster: not-a-read`** applies to the line it trails, or to the next line of
code when the comment stands alone. String literals on that line are not
recorded as naming workspace paths.

```elixir
# aster: not-a-read -- a temp fixture, not the repo's own script
File.write!(Path.join(source, ".devbox-setup/setup.sh"), script)
```

```typescript
await writeFile(join(dir, "config/app.yaml"), yaml); // aster: not-a-read
```

```python
# aster: not-a-read
os.makedirs(os.path.join(tmp, "config/generated"))
```

```go
os.WriteFile(filepath.Join(dir, "config/app.yaml"), data, 0o644) // aster: not-a-read
```

```rust
// aster: not-a-read
fs::write(dir.path().join("config/app.yaml"), yaml).unwrap();
```

A literal spanning several lines counts on the line where it starts. For a
call spread over several lines, put the comment on the line that holds the
literal.

**`aster: reads <path>...`** declares paths the enclosing definition reads
that its literals do not show. Paths are workspace-relative; `//` and `./`
prefixes are accepted, and globs (`config/*.yaml`, `fixtures/**`) match any
changed file they cover. A directory covers everything beneath it. Put the
comment inside the definition, or on the line before it:

```elixir
test "loads every environment" do
  # aster: reads config/dev.exs config/prod.exs
  for env <- ~w(dev prod), do: Config.load(Path.join(config_dir(), "#{env}.exs"))
end
```

```typescript
// aster: reads schemas/**/*.json
it("validates every schema", () => { /* reads them through a directory walk */ });
```

The definition is then selected whenever a changed file matches, exactly as if
it held a literal naming that file: its tests, and the tests that reach a
helper it annotates, run. A read declared in another project adds its tests; it
does not tell the changed file's own project which of its tests read the
file, so that project still runs in full when none of its own code names the
file. A `reads` comment is honoured in any definition, in
test code or not, because the definition it sits in is what changes.

`reads` also declares the literals of its definition real reads, so
`aster check` does not report them as `suspicious-path-literal` and there is
no need for a contradicting `aster: not-a-read`. A literal is covered when the
path it names equals, is an ancestor directory of, or is matched by a declared
path or glob, or when it is the trailing whole components of a declared
entry's directory (`"scripts/#{name}.aascript"` joined onto a base that is not
the root is covered by `reads services/x/configs/scripts/*.aascript`, but not
by `.../myscripts/*.aascript`). A `reads` in another definition does not cover
it.

**Editing an annotation is a change to the definition it belongs to.**
Adding or removing a comment normally selects nothing, but an annotation
changes what its definition names, so the tests that reach that definition
run once when one is added, changed or removed. Other comments stay inert, and
so do unknown `aster:` directives (`aster check` reports them).

Annotations are part of each file's cached facts; upgrading Aster starts a
fresh facts cache.

### Checking the configuration with `aster check`

`aster check` lints the configuration and annotations that `--related`
depends on. It reports what makes CI run more than it should, or never run
something at all. It changes no selection.

```console
aster check                      # all rules, human-readable
aster check --strict             # exit 1 on any finding
aster check --rule bad-consumes  # only these rules (repeatable)
aster check --entry test-ci      # name the target CI requests (repeatable)
aster --json check               # machine-readable
```

Exit status: `0` when there are no findings or only warnings, `1` when a
finding is an error (or on any finding with `--strict`), `2` when the
configuration cannot be loaded.

Each finding has a stable rule id, a severity and a location: `file:line` for
source findings, a project or target address (`//services/api:test`) for
configuration findings.

| Rule | Severity | Reports |
| --- | --- | --- |
| `unnarrowable-test-command` | warning | A test target whose command contains a test runner Aster can narrow, but whose shape Aster refuses to narrow, so `--related` runs the whole target whenever it selects it. This includes a package script that contains a runner Aster cannot narrow ("package script test-ci contains vitest run, which Aster cannot narrow"), and an entry target (`--entry`, `[check] entries`, a lane's `target`) whose command is not inert and not narrowable: a script file (`./test-ci.sh`, `bash tools/run.sh`), which Aster does not read, or a package script with no runner. These are the targets `--related` reports as "not a test command Aster can narrow; running as written". The reason is the one the narrowing computes: a substitution (`$(...)`, backticks, `{files}`), a shell operator, an interpreter running a script it cannot read to the end (`bash -c 'a && mix test && b'`), an expansion in the program position, a runner of another language than the project's, or a program in front of the runner that is not listed in `[affected.related] wrappers` (`mise exec node@24 -- vitest run`). Configured wrappers are honoured. |
| `suspicious-path-literal` | warning | A literal in a test that names an existing workspace path, carries no `not-a-read` or covering `reads` annotation, and is an argument of a write-like call (write, mkdir, touch, the destination of a copy or rename) or a non-first argument of a path join whose base is not a workspace root expression. Not reported when an `aster: reads` entry in the same definition declares the path (see [Correcting which paths a test reads](#correcting-which-paths-a-test-reads)). Suggests `aster: not-a-read` if the code does not read the repository path, or `aster: reads` / leaving it if it does. |
| `bad-related-rule` | error | An `[affected.related]` rule that no longer matches the workspace: a `[[affected.related.boundary]]` glob that matches no source file, a `[[affected.related.reads]]` `files` glob that matches no source file or `paths` entry that matches nothing, a dispatch rule (written out or from a pack) whose behaviour no module takes on, an `inert_uses` module no module uses, or a `compile_attributes` name no module sets. Each silently does nothing. |
| `bad-consumes` | error | A `[consumes."//x"]` key that is not a project, or a `files` glob that matches no source file. (A key that is missing from `depends_on` is already a configuration error, exit `2`.) |
| `orphan-test-target` | warning | A test target that no entry target reaches through `depends_on` or `selected_by`, so CI never runs it. A target is not reported when a reached target runs the same runner over the project's whole suite (including a shard that `cd`s into the project) and the target only names some of its test files without picking tests by `--include`, `--only`, `--tag` or the like. A target whose command is a package script that a reached target calls (`pnpm <script>`, `pnpm run <script>`, `npm run <script>`, `yarn <script>`, through nested scripts), or whose script only calls such scripts, is reached too. A whole-suite run through a package script (`pnpm test`, `npm run test:ci`, `yarn test`, `bun run test`) counts as its script's runner (vitest, jest, mocha, `bun test`, `node --test`), following `&&` chains into other scripts; `pre`/`post` hooks are not followed. `pnpm exec vitest run` and `vitest run` are the same runner. An `alias` entry reaches the target it aliases. A reached `cargo test` or `cargo nextest run` with `--workspace` (or `--all`) covers `cargo test` and `cargo nextest run` in every project below that project's directory, unless that command picks packages, targets or tests (`-p`, `--test`, `--`, `-E`). `go test ./...` is a whole suite, `.venv/bin/python -m pytest` is `python -m pytest`. A `--config <file>` is not a test file, and a target that passes `--config` is covered only by a whole-suite run with the same `--config`. |
| `stale-annotation` | error | An `aster: not-a-read` whose line holds no path-naming literal, an `aster: reads` path that matches nothing, or an unknown `aster:` directive. |
| `stale-allow-orphan` | error | A `[check] allow_orphans` entry that names no test target of the workspace, or a target that an entry already reaches (so it is not an orphan and the entry does nothing). |
| `uncaptured-test-results` | warning | A test target whose per-test results Aster cannot capture, so `--retry-failed` cannot rerun its failing tests and quarantine cannot excuse a flaky one. It applies to every test target, entry targets (`--entry`, `[check] entries`, a lane's `target`) included, and is reported even when `--related` can narrow the command or `allow_unnarrowable` lists it: a fixed proof still needs results. The three result rules (`uncaptured-test-results`, `unquarantinable-test-results`, `unretryable-test-target`) all ask the functions the executor uses, so a target is reported exactly when a run would record no tests for it, could not quarantine a failure of it, or could not retry one. The message says why: it runs a script file, a package script chain Aster cannot read or one of whose runner steps it cannot plan, a runner inside a compound command, a runner behind a program that is not a configured wrapper, or a runner whose flags or config choose their own reporters. The rule asks the function the executor plans every command with (configured wrappers included), so a target is reported exactly when a run would record no tests for it. A target that declares its report (`[targets.X] report = { .. }`) is captured and is not reported. A command that runs no per-test runner at all is listed in `[check] allow_no_test_results`. |
| `unquarantinable-test-results` | warning | A captured test target whose failing test quarantine could not excuse: its results can be partial (the reason names why, for example a `node --test` buried in a shell chain, a project that configures its own ExUnit formatters, or a JUnit path Aster cannot resolve), or the failing exit code cannot be read as the runner's "tests failed" code (Gradle and Maven, a declared report on a script). |
| `unretryable-test-target` | warning | A captured test target whose failed test `--retry-failed` could not rerun: a flag that stops at the first failure (`-x`, `--bail`, `--max-failures`, `-failfast`), `cargo test` without `--no-fail-fast`, Gradle and Maven, or a script Aster cannot narrow. A declared report on a command whose runner Aster recognises is retried; one on a script is not. |
| `stale-allow-no-test-results` | error | A `[check] allow_no_test_results` entry that names no test target of the workspace, or a target whose results Aster captures now. |
| `stale-allow-unnarrowable` | error | A `[check] allow_unnarrowable` entry that names no test target of the workspace, or a target that `--related` narrows now (so it produces no `unnarrowable-test-command` finding and the entry does nothing). |

**What counts as a workspace root base.** A join such as
`Path.join(base, "config/app.yaml")` is reported when `base` is not
recognisably the repository: its text does not mention `cwd`, `root`,
`workspace`, `repo`, `dirname`, `__DIR__`, `__file__`, `import.meta`,
`CARGO_MANIFEST_DIR` or the like (scratch names such as `tmp`, `temp`,
`sandbox`, `fixture` never count), the variable it names is not assigned from
such an expression in the same file (`@configs Path.expand("..", __DIR__)`),
and it is not itself a path literal. A relative operand (`../x`) is not
reported, since the base is then usually the file's own directory. These are
text heuristics: the rule points at candidates, it does not prove a read or a
write.

**Which targets are test targets.** A target is a test target when its command
(looking through configured wrappers, `bash -c '...'` scripts and shell
operators) contains a command that its project's plugin recognises as a test
runner: `mix test`, Vitest, Jest, `pytest`, `go test`, `cargo test`, and the
others `--related` narrows. A script Aster cannot read as a test runner is not
reported, since it is not known to be a test, unless it is an entry target
(below) or a package script that contains a runner Aster cannot narrow. Targets named `watch`, or ending in
`:watch`, `-watch` or `_watch`, are skipped: they run on a developer's
machine. A shell operator written outside a `bash -c` script is already
rejected when the configuration loads, so it never reaches this rule.

**Entry targets.** `orphan-test-target` needs to know which targets CI
requests. The entries are the `--entry` flags, `[check] entries` in the root
`aster.toml`, and the `target` of each `[affected.lanes]` entry. Without
lanes, those `--entry` flags and `[check] entries` are roots in every
project. With lanes, a project is a root only where some lane admits it, and
a lane with no `target` of its own uses the same entries. The rule is
skipped, and says so, when no entry is known: set `[check] entries`, pass
`--entry`, or give a lane a `target`. This is a reachability check over the
declared graph, so it cannot know about a CI step outside Aster that runs a
target by name; add that target to `entries`.

**Allowing an orphan.** A test target that is meant to run by hand (a
benchmark, an explorer) is listed in `[check] allow_orphans` in the root
`aster.toml`, by address: `allow_orphans = ["//benchmarks:test"]`.
`orphan-test-target` does not report it. When the entry stops being needed,
because the address names no test target or an entry now reaches the target,
`stale-allow-orphan` reports it as an error so the list does not rot.

**Accepting a fixed test command.** A target whose command is meant to stay
as written is listed in `[check] allow_unnarrowable` by address:
`allow_unnarrowable = ["//infra/services/api:test-ci"]`.
`unnarrowable-test-command` does not report it. Use it for a command that is
one fixed proof, such as an infrastructure bring-up script, a model checker,
or a script that builds an image and runs it, where running part of it
proves nothing. Do not use it because narrowing the command was not worth the
effort: put the runner command in the target, or split the script, instead.
When the target is narrowable later, or is gone, `stale-allow-unnarrowable`
reports the entry as an error so the list does not rot. An entry is checked
against the entry targets Aster knows (`[check] entries`, `--entry`, lane
targets), so set `entries` in the root `aster.toml` when you use it.

**Accepting a target with no per-test results.** Declare its report first
(`[targets.X] report = { format = "junit" }`, see [Test
tracking](docs/test-tracking.md)), so retries and quarantine work where the
command writes one. A target that runs no per-test runner at all (a single
compile check, a model checker, an infrastructure bring-up script) is listed
in `[check] allow_no_test_results` by address. When the target is captured
later, or is gone, `stale-allow-no-test-results` reports the entry as an error.

**Disabling a rule.** In the root `aster.toml`:

```toml
[check]
entries = ["test-ci"]            # targets CI requests, for orphan-test-target
allow_orphans = ["//benchmarks:test"] # test targets run by hand, not reported
allow_unnarrowable = ["//infra/bring-up:test-ci"] # fixed commands, not reported
allow_no_test_results = ["//infra/bring-up:test-ci"] # no per-test runner, not reported
disable = ["orphan-test-target"] # rule ids to skip
```

`aster check --rule` takes precedence over `disable`.

**Speed.** `aster check` reads the same facts cache as `--related` (see
above), so a warm run parses only files that changed. Only the files that
hold a candidate literal are parsed a second time to see the call around it.

**Not checked.** `bad-consumes` does not report a `[consumes]` entry whose
reads the source graph already finds anyway: deciding that needs the analysis
run with and without the entry, which is not cheap. `suspicious-path-literal`
is a list of common standard-library names per language (Elixir `File`,
Node `fs`, Python `os`/`shutil`/`pathlib`, Go `os`, Rust `std::fs`), so a
write through a wrapper function of your own is not seen.

### Splitting an affected run into lanes

A lane is a named subset of projects in the root `aster.toml`, for CI that
gives each group of projects its own job:

```toml
[affected.lanes.backend]
include = ["//services/..."]
exclude = ["//services/web/..."]

[affected.lanes.web]
include = ["//services/web/..."]
```

```console
aster affected test --base=main --dependents --lane backend
aster --json affected test --base=main --related --dry-run --lane backend --lane web
```

`--lane` keeps the affected projects the lane matches, after dependents are
added; the targets they depend on still run. Repeat it with `--dry-run` to
plan several lanes from one analysis of the change: each lane gets the plan it
would get alone, and `--json` prints them under `lanes`, keyed by lane name.
Running takes one lane per invocation.

A lane can also say what it runs and what its runner needs:

```toml
[affected.lanes.browser]
include = ["//services/web"]
name = "Browser proofs"        # display name; defaults to the lane key
target = "browser-e2e"         # run this target instead of the requested one
toolchains = ["python"]        # needed beyond the plugins of the projects it runs
matrix = { runner = "large" }  # free-form; copied into the lane's matrix row
```

Only projects that define the lane's target are selected. Every JSON plan
lists `toolchains`: the plugins (`nodejs`, `go`, `rust`, …) of each project the
plan runs a target in, including target dependencies, plus the lane's
`toolchains`. A runner installs exactly those.

### Fanning lanes out as a CI matrix

`--matrix` plans every configured lane (or the `--lane`s given) from one
analysis of the change and prints a JSON array with one row per lane that has
something to run. Lanes the change does not reach have no row.

```console
$ aster affected test --base=main --related --matrix
[{"lane":"backend","name":"backend","target":"test","toolchains":["go"]},
 {"lane":"browser","name":"Browser proofs","target":"browser-e2e","toolchains":["nodejs","python"],"runner":"large"}]
```

Each row has `lane`, `name`, `target`, `toolchains`, and the lane's `matrix`
fields at the top level; a `matrix` field may not reuse one of those four
names. `--matrix` fails when no lanes are configured, so a missing section
cannot pass as "nothing to run". Any CI system that fans a list out into parallel
jobs can use it: one job per row, each running the same command with its
lane, so the plan and the run come from the same selection rules.

```console
aster affected test --base=main --related --lane "$LANE"
```

[GitHub Actions](docs/ci/github-actions.md#fanning-lanes-out-as-a-job-matrix)
has a worked workflow.

### Replaying a plan instead of repeating the analysis

Under `--related` every job of a matrix repeats the source-level analysis the
plan job already did, which costs seconds to half a minute of a job's runner.
`--plan-out FILE` stores the plan, and `--plan-in FILE` runs one lane from it:

```console
aster affected test --base=main --related --matrix --plan-out plan.json
aster affected test --base=main --related --lane "$LANE" --plan-in plan.json
```

`--plan-out` works with `--matrix` and `--dry-run`. The file holds every lane
planned: the `--dry-run --json` plan, with the narrowed command of each
target, and what execution needs (selected projects, command overrides). It
also holds the key it is valid for: the commits `--base` and `--head` (default
`HEAD`) resolve to, the mode (`related`, `dependents`, `changed` or `all`), the
requested target, `--dependents`, `--only-affected-files`,
`--warnings-as-errors`, `--lang`, a digest of the changed files after
`affected.ignore` (uncommitted and untracked files included, and without
`--head` their content, so an edit after the plan was made is a different
plan), a digest of the
discovered projects and their targets, and the Aster version.

`--plan-in` replays a lane only when all of this holds, and otherwise logs one
line on stderr that says which check failed and runs the analysis as if the
flag were absent:

```text
[aster] --plan-in plan.json: base differs (plan has "4f2c...", this run has "9a1e..."); analysing instead
```

- the file exists, parses and has the supported schema;
- its key equals this invocation's key (any field above);
- exactly one `--lane` is given, the plan has it, and the lane runs the same
  target as now;
- every project the lane names is still discovered;
- under `--dry-run`, `--json` is set (the text plan is built from the
  analysis).

A replay prints the same `--json` plan a fresh analysis does, and runs the
same targets with the same commands. It does not carry anything the key does
not name: a plan is for one tree. Write it and replay it from checkouts of the
same commit with the same uncommitted state. A job that adds or edits files
before it runs `affected` changes the changed-file digest and falls back,
which is safe but pays for the analysis. That includes the plan file: keep it
outside the checkout (`$RUNNER_TEMP`) or under `.aster/`, which `affected`
never counts as a change.

`--plan-in` and `--matrix` cannot be combined, nor can `--plan-in` and
`--plan-out`.

### Where `affected` spends its time

A run of `affected` that is not `--quiet` ends its planning with one stderr
line naming the phases, so a long gap before the first target can be
attributed:

```text
[aster] affected phases: discover 1.1s, changes 0.6s, plan-in 0.0s, graph 0.0s, related 22.3s, select 0.2s, narrow 0.1s, quarantine 0.3s, total 24.6s
```

- `discover`: finding projects and targets;
- `changes`: reading the changed files from Git and applying `affected.ignore`;
- `plan-in`: reading and checking a stored plan (zero without `--plan-in`);
- `graph`: building and checking the project graph;
- `related`: the `--related` source analysis (zero without it, and under a
  replay);
- `select`: lane selection and declared inputs, added up over the lanes;
- `narrow`: choosing narrowed commands, added up over the lanes;
- `quarantine`: loading the quarantine list, when results are recorded.

A replay marks the line `(replayed plan)`. `--verbose` adds the breakdown of
`related`.

### Running everything

`--all` treats every project as changed: each lane selects every project it
includes that defines the target, and targets run in full. A scheduled or
post-merge run uses the same command, lanes and matrix as a change-driven
one:

```console
aster affected test --all --matrix
aster affected test --all --lane backend
```

`--dependents` and `--related` have no effect with `--all`, and `--base` is
not read. With or without lanes, `--all` skips projects that do not define the
target.

### Inputs outside the project directory

A changed file selects the project whose directory holds it. A target that
reads files elsewhere in the workspace declares them in
`cache.workspace_include` (see [Cache behavior](#cache-behavior));
a change to one of them also selects that target's project, and the target
runs in full, since its own sources did not change:

```toml
[targets.browser-e2e]
command = "./scripts/browser-e2e.sh"
cache = { workspace_include = ["scripts/browser/**", ".tool-versions"] }
```

Only the requested target's (or the lane's target's) declarations count, and
the selection does not extend to that project's dependents.
Plugin defaults such as a root lockfile still only affect the cache key.

## Watch mode

```console
aster watch //services/api:build
aster watch //services/api:dev --debounce 500ms
```

Watch mode observes the requested targets and their transitive dependencies.
Non-stream prerequisites run before a `stream = true` target starts. Relevant
source changes received during a build are preserved for the next cycle.

Configure filesystem behavior in the root `aster.toml`:

```toml
[watch]
ignore = ["coverage/**"]
suppress_paths = ["services/web/priv/static/assets/**"]
debounce_ms = 300
```

Built-in ignores cover common VCS, dependency, and build-output directories.
They apply to watch mode only. Discovery always skips `.git` and
`node_modules` and otherwise follows `.gitignore` and the root `ignore` list.
During the cooldown window, only configured `suppress_paths` are dropped; use
them for generated paths that would otherwise create feedback loops.

## Development services

`aster services up` runs a configured set of long-lived targets in one supervised
dashboard:

```console
aster services up
aster services up intern
aster services up --no-ui
aster services up --dry-run
aster services up --daemon
aster services up main --proxy
```

Set `daemon = true` under `[dev]` to keep service ownership in Aster's per-user
daemon by default. Ordinary `aster services up` still opens the dashboard, but
`q` only detaches it; the bundle continues running. Re-running the command
reattaches, and `r` restarts the focused service through the supervisor. Use
`--no-ui` for a detached launch, `services list` to inspect worktree bundles,
`services down [group]` to stop them, or `services daemon stop` for all bundles.
The explicit `--daemon` flag remains a headless one-shot launch. If that
launch fails before the supervisor is ready, the error includes the supervisor's
startup output and the path of the retained startup log in the daemon runtime
directory, not under `.aster/logs`.

Services belong to the workspace directory that started them. Removing, renaming,
or replacing that directory shuts down its services through the supervisor's
normal child cleanup, including headless and `--no-watch` runs. Reusing the same
path starts a new bundle; other workspaces keep running. This does not manage
servers launched outside Aster, or wait for shutdown before files are removed.
After upgrading, restart existing bundles to pick up this behavior. The shared
daemon also adopts the new launch behavior when it next starts; it exits normally
once all its bundles have stopped.

`services list` prints one row per service. STATE is the bundle state
(`starting`, `running`, or `stopping`) unless the supervisor has published
`service-state-<bundle>.json`. A live service then stays `running`, and a
crashed service shows `exited (code N)` or `exited (signal SIGKILL)` (an
unnamed signal renders as `exited (signal N)`). `--json` adds `service_state`
and does not change existing fields. A missing or unreadable state file keeps
the bundle state. `services ports` keeps the lease status (`active` or
`orphaned`) and appends that same exit detail, so a dead service is not shown
as plain `active`.

The per-user daemon keeps its socket, pid, and log in `$XDG_RUNTIME_DIR/aster-daemon-v1`
when `XDG_RUNTIME_DIR` is set, and otherwise in `/tmp/aster-daemon-v1-<uid>`. That
directory is independent of `$TMPDIR`, mode 0700, and owned by the effective user,
so workspaces started with different temporary directories share one daemon.
`ASTER_DAEMON_RUNTIME_DIR` selects another directory with the same ownership rules.
`<dir>/daemon.sock` must fit the platform Unix socket path limit (`SUN_LEN`, about
104 bytes on macOS). A path that is too long fails immediately and names the path
and that limit, instead of waiting out daemon startup. Dynamic port leases live in
`$HOME/.cache/aster/port-leases-v1`; see [Concurrency across local workspaces](#concurrency-across-local-workspaces).

Service stdout, stderr, and Aster lifecycle messages are also persisted to
`.aster/logs/<worktree>/<service>/logs.txt` in the workspace. Each service log
is capped at 10 MiB; Aster truncates it and continues writing when it reaches
the limit. Read one through the system pager from a terminal, or emit raw text
when piping or redirecting:

```console
aster services logs platform-backend
aster services logs platform-backend | grep ERROR
aster services logs platform-backend > platform-backend.log
```

Interactive output honors `$PAGER`, then falls back to `less` or `more`.

List every current allocation for this worktree, including separate supervisor
instances and crash-left listeners:

```console
aster services ports
aster --json services ports
```

Human output maps primary ports to service names and includes all dependency
ports. JSON returns a stable `workspace`/`instances` object; each instance has
its supervisor PID, `active` or `orphaned` status, service mappings, and the
complete named-port map. When the supervisor has published a service exit,
human STATUS appends it (for example `active, exited (signal SIGKILL)`) and
JSON adds `service_state` on that service mapping.

Clear stale or orphaned processes from development ports before starting the
stack again:

```console
aster services kill-ports --dry-run     # inspect every known worktree port
aster services kill-ports               # clean every known worktree port
aster services kill-ports api web 4011  # clean named and explicit ports
```

The command sends a graceful termination request to each listener, waits
briefly, then force-kills listeners that still hold a selected port. It targets
only processes that own the selected listening ports. An explicit numeric port
need not appear in `aster.toml` and can be cleaned from outside an Aster
workspace. `kill-ports` also stops the supervisor holding those port leases.
`services down` and `services daemon stop` still do not.

Run `scripts/test-dynamic-service-ports` for a standalone lifecycle smoke test.
It builds Aster, creates a temporary Git workspace with three dynamic services,
and reports PASS/FAIL for graceful shutdown and crash-plus-`kill-ports`
recovery. Set `ASTER_BIN` to test another binary or `ASTER_KEEP_TEMP=1` to keep
the generated workspace and logs.

Targets named `dev` remain ordinary targets (`aster dev <project selectors>`).
If a project has a target named `services`, run it explicitly with
`aster target services <project selectors>`. The same escape hatch works for
any target name that conflicts with a built-in Aster command.

Services are mappings to ordinary `stream = true` targets. Their non-stream
target dependencies are pre-start steps: Aster runs them before the service
starts and again before a dependency-triggered or manual restart. The same
transitive target graph determines which project directories are watched.

Services can be collected into named groups in the root `aster.toml`:

```toml
[dev.ports.intern-control]
env = "INTERN_CONTROL_PORT"
default = 5001

[dev.service_groups]
main = ["platform", "developer-portal", "user-portal", "agent-network"]
intern = { services = ["intern-postgres", "intern-data", "intern-ctl", "intern-gateway", "intern-fe"], control_port = "intern-control" }
```

`aster services up intern` runs that group. With no group argument, Aster runs
the `main` group plus services that do not appear in any group. When no `main`
group exists, the default remains all ungrouped services. A service may belong
to more than one group. The array form uses `[dev].control_port`. The detailed
form can set a named `control_port`, allowing multiple groups to run concurrently
without their control sockets conflicting. A detailed `main` group also supplies
the control port for `aster services up` with no group argument.

The dashboard uses scalable colored service tabs beside one focused log
stream. Use `h`/`l` or click a tab to switch services, drag the divider or use
`[`/`]` to resize, and scroll the service list independently when it exceeds
the terminal height. It also supports fullscreen logs (`f`), wrapping (`w`),
search (`/`), mouse line selection and clipboard copy (`y`), browser opening
(`o` or `[open]`), manual restart (`r`), and the `?` controls overlay. Press
`m` to disable dashboard mouse capture when native terminal selection is
preferred.

Configure the harness in the workspace-root `aster.toml`:

```toml
[dev]
daemon = true
port_env_files = [".env", ".env.local"]
control_port = "control"

[dev.ports.api]
allocation = "dynamic"
range = [4000, 4099]
preferred = 4000

[dev.ports.web]
env = "WEB_PORT"
default = 3000
offset_from = "api"
offset_base = 4000
saturating_offset = true

[dev.ports.control]
env = "CONTROL_PORT"
default = 5000

[dev.services.api]
target = "//services/api:dev"
port = "api"
open_path = "/health"
env_files = ["services/api/.env"]
port_env = { PORT = "api", WEB_PORT = "web" }
inherit_env = ["GOOGLE_CLOUD_MODE"]
order = 10

[dev.services.web]
target = "//services/web:dev"
port = "web"
port_env = { PORT = "web" }
env = { API_URL = "http://localhost:{ports.api}" }
order = 20
```

### Local HTTPS edges

A TLS edge is supervised like any other service, but terminates HTTPS and
routes browser traffic to other services by their named ports. Certificate
trust is an explicit setup step; `services up` never installs software or
changes the host trust store.

```toml
[dev.ports.https]
default = 8443

[dev.services.local-edge]
port = "https"
open_path = "/"
tls_proxy = { certificate_hosts = ["app.example.test", "*.local.example.test"], open_host = "app.example.test", dns_domain = "example.test", routes = [{ host = "app.example.test", upstream_port = "web" }, { host_suffix = ".local.example.test", open_host = "demo.local.example.test", upstream_port = "api" }] }
```

On macOS with fish:

```fish
brew install mkcert dnsmasq
aster services tls setup local-edge
aster services up
```

`setup` runs `mkcert -install`, writes a mode-0600 key under
`.aster/tls/local-edge/`, and verifies that `dns_domain` resolves to loopback.
Configure wildcard DNS separately (for example, dnsmasq
`address=/.example.test/127.0.0.1`). If Chrome cached an earlier DNS failure,
fully quit it and reopen it; also disable Chrome Secure DNS if it bypasses the
macOS resolver. Aster prints the same checks when DNS validation fails.

The proxy binds only to `127.0.0.1`, routes only to configured named ports,
and supports HTTP upgrades for development WebSockets/HMR. A suffix route may
accept names deeper than a static wildcard certificate covers. For those SNI
names, Aster asks `mkcert` for an exact certificate on first use and caches it
under `.aster/tls/<edge>/hosts/`; issuance is restricted to configured routes
and capped at 64 exact certificates per edge to bound local resource use.
Use port 8443 when the operating system restricts unprivileged processes from
binding port 443. Do not run the complete development stack as root.

When a TLS route points to another service's named port, that service's
dashboard `[open]` action uses the route's HTTPS hostname. Exact routes infer
it from `host`. To publish an open URL for a suffix route, configure a concrete
`open_host`; a suffix alone does not identify which tenant hostname to open.

Named ports have two allocation modes. Existing integer and detailed definitions
are static; a detailed static definition may say `allocation = "static"`
explicitly. A dynamic root uses `allocation = "dynamic"`, an inclusive `range`,
and an optional `preferred` candidate. Aster atomically claims the root and its
selected derived ports, skips ports leased by another Aster supervisor or bound
by another process, and holds the leases until the supervisor exits.
Each supervisor also writes a worktree-scoped allocation manifest. Normal
shutdown removes it after child teardown. If the supervisor crashes and leaves
an orphan listener, `services kill-ports` uses the retained manifest to resolve
dynamic names and removes it after the complete recorded bundle is free.
Explicit numeric cleanup remains available for non-Aster listeners.

`port_env_files` participate only in static named-port resolution. A service receives
only a small process baseline (`PATH`, home/user, temporary-directory, locale,
shell, and terminal variables), its own `env_files`, explicit `env`,
`ASTER_SERVICE_NAME`, and (when it has a port) `ASTER_SERVICE_PORT`; leading
target-command environment assignments take final precedence. Other ambient
variables are intentionally not inherited unless their names appear in that
service's `inherit_env` allowlist. Process environment values named by a port's
`env` field take precedence over `file_env` values from those files. When
`file_env` is omitted, the `env` names are also checked in the files. An
`offset_from` port adds the positive delta from `offset_base`, which is useful
for collision-free worktree stacks. By default, a source below the baseline is
an error; `saturating_offset = true` clamps that delta to zero.

`port_env = { PORT = "api" }` injects a resolved named port after service env
files are loaded, so stale checked-in values cannot override an allocation. A
key cannot appear in both `port_env` and `env`. `{port}` and `{ports.<name>}`
remain available in service target commands and `env` for composite values such
as URLs. Port references do not implicitly start services; groups remain the
process-selection contract. These templates are separate from the `{files}`
target capability. `open_path` controls the dashboard's browser URL.

### Optional service proxies

A service can declare a proxy target without changing its normal launch. Pass
`--proxy` to insert every proxy configured by the selected service group:

```toml
[dev.ports.platform]
default = 4000

[dev.ports.platform-proxy-upstream]
allocation = "dynamic"
range = [14000, 14999]

[dev.services.platform]
target = "//services/platform:dev"
port = "platform"
port_env = { PHX_PORT = "platform" }

[dev.services.platform.proxy]
target = "//services/go/platform-proxy-logger:dev"
upstream_port = "platform-proxy-upstream"
env = { PLATFORM_PROXY_LISTEN_ADDR = "127.0.0.1:{proxy.listen_port}", PLATFORM_PROXY_UPSTREAM_URL = "http://127.0.0.1:{proxy.upstream_port}" }
```

Without the flag, `platform` binds its advertised `platform` port directly.
With `aster services up main --proxy`, the generated `platform-proxy` sidecar
binds that same advertised port and Platform binds `platform-proxy-upstream`.
`services ports`, `{ports.platform}`, and other service discovery continue to
report the original `platform` port. For the underlying service, `{port}`,
`ASTER_SERVICE_PORT`, and `port_env` entries that reference its own port switch
to the upstream port.

Proxy commands and proxy `env` values support `{port}` for the advertised port,
all normal `{ports.<name>}` templates, plus `{proxy.listen_port}` and
`{proxy.upstream_port}`. Aster also supplies `ASTER_PROXY_SERVICE_NAME`,
`ASTER_PROXY_LISTEN_PORT`, and `ASTER_PROXY_UPSTREAM_PORT`. The upstream port is
leased only when proxy mode is enabled. If a daemon-managed group is already
running in the other mode, stop it with `aster services down <group>` before
relaunching. Proxy output is available through `aster services logs
<service>-proxy`.

When `control_port` is configured, Aster accepts the platform launcher's
line-delimited JSON commands on localhost: `status`, `list_services`,
`restart` (with a `service` field), `restart_all`, and `shutdown`. Aster prints
the path to a per-run token file; state-changing requests must include its
contents as the JSON `token` field. Read-only requests do not require it.

### Concurrency across local workspaces

On Linux and macOS, target execution shares one per-user host budget. Use
`aster --jobs 2 run //app:build` or `ASTER_JOBS=2 aster affected test` to set it.
The initial default is the smaller of four and the available CPU count. Later
invocations without an explicit setting reuse the host's value. While any run
or surviving command owns the execution epoch, a different explicit value is
an error; change it once those runs finish. Cache hits and skipped targets do
not take execution slots. Streaming output uses the same admission boundary.

State lives in `$HOME/.cache/aster/execution-v1`, independent of a job's
`TMPDIR`. `ASTER_EXECUTION_DIR` selects an absolute alternative directory for
isolated tests or independently managed budgets. Callers using different state
directories, users, machines, or older Aster binaries do not share a bound.
Do not delete active lockfiles: OS locks attach to their inodes.

Dynamic dev-service ports share leases the same way, in
`$HOME/.cache/aster/port-leases-v1` (created mode 0700). If `HOME` is unset,
leases fall back to `/tmp/aster-port-leases-v1-<euid>`, a fixed `/tmp` path rather
than `$TMPDIR`. `ASTER_PORT_LEASE_DIR` selects another directory. Workspaces
started with different temporary directories and the same home therefore allocate
disjoint dynamic ports. The per-user service daemon uses
`$XDG_RUNTIME_DIR/aster-daemon-v1` or `/tmp/aster-daemon-v1-<uid>`, overridable
with `ASTER_DAEMON_RUNTIME_DIR`; see [Development services](#development-services).

`exclusive_resources` retains its existing within-invocation behavior for bare
names. Explicit scopes additionally coordinate independent Aster processes:

```toml
[targets.test]
command = "mix test"
exclusive_resources = ["host:local-postgres", "workspace:generated-fixtures"]
```

`host:` names share one host namespace. `workspace:` names are qualified by the
canonical workspace root. Distinct workspaces can therefore run their own
fixture generators concurrently. Admission acquires resources and a slot as a
nonblocking set, releasing partial acquisitions while waiting. Dependency
prerequisites do not reserve their dependents' capacity.

A short-lived execution supervisor holds each command's permits until its
process group and nested borrowers finish, including when the scheduling Aster
process is killed. Targets may close inherited file descriptors. Cancellation
and a second signal propagate through nested supervisors. Directly killing the private execution supervisor, or commands detaching
with `setsid` and leaving its process group, is outside this lifetime contract;
use `aster services` for independent long-lived services. Service
bundles have their own supervisor lifecycle and do not consume build slots.

Nested Aster invocations borrow the parent's slot and serialize within that
command family, including concurrent sibling invocations. They do not each
acquire another full host budget. Ancestor-owned named resources are inherited;
new nested resources must follow the ancestor's last resource in lexical order
or Aster reports the lock-order error instead of deadlocking. Nested callers
must retain the same execution directory. This bounds admitted command families,
not every compiler thread: configure Cargo jobs, Mix dependency partitions and
other language-runner parallelism to fit the host too.

Library embedders opt into this protocol with
`aster::executor::admission::enable(current_exe)` and dispatch
`internal_invocation()` before their normal CLI. The Aster binary does both;
embedding applications which do not enable it retain their existing executor
behavior. Windows retains its existing process/job behavior; host admission is
not enabled there.

## Community

See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup and pull-request
checks. Use [GitHub Discussions](https://github.com/ArchAstro/aster/discussions)
for usage questions and design conversations, and the issue forms for
reproducible bugs and feature requests; the full support policy is in
[SUPPORT.md](SUPPORT.md).

Please report vulnerabilities privately as described in
[SECURITY.md](SECURITY.md). Community expectations and project decision-making
are documented in [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) and
[GOVERNANCE.md](GOVERNANCE.md).

## License

[MIT](LICENSE)
