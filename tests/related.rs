#![allow(clippy::disallowed_macros)] // test diagnostics may use std print macros
//! End-to-end tests for `aster affected --related`: source-level selection
//! of the tests a change reaches.

use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// A mise shim can spawn and still exit 1 when no Go version is selected.
fn go_toolchain_available() -> bool {
    Command::new("go")
        .arg("version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn skip_without_go() -> bool {
    if go_toolchain_available() {
        false
    } else {
        eprintln!("skipping: go is not installed");
        true
    }
}

struct Workspace {
    tmp: TempDir,
}

impl Workspace {
    /// A committed git workspace holding `files`.
    fn new(files: &[(&str, &str)]) -> Self {
        Self::with_config("", files)
    }

    /// [`Self::new`] with this root `aster.toml`.
    fn with_config(config: &str, files: &[(&str, &str)]) -> Self {
        let workspace = Self {
            tmp: TempDir::new().unwrap(),
        };
        workspace.git(&["init", "-q", "-b", "main"]);
        workspace.git(&["config", "user.email", "test@test.com"]);
        workspace.git(&["config", "user.name", "Test"]);
        workspace.write("aster.toml", config);
        for (path, content) in files {
            workspace.write(path, content);
        }
        workspace.git(&["add", "-A"]);
        workspace.git(&["commit", "-q", "-m", "initial"]);
        workspace
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    fn git(&self, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.root())
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?} failed: {output:?}");
    }

    fn write(&self, path: &str, content: &str) {
        let full = self.root().join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, content).unwrap();
    }

    /// Replace `from` with `to` in `path`.
    fn edit(&self, path: &str, from: &str, to: &str) {
        let full = self.root().join(path);
        let content = fs::read_to_string(&full).unwrap();
        assert!(content.contains(from), "{path} does not contain {from:?}");
        fs::write(full, content.replacen(from, to, 1)).unwrap();
    }

    fn aster(&self, args: &[&str]) -> std::process::Output {
        self.aster_with(args, &[])
    }

    fn aster_with(&self, args: &[&str], env: &[(&str, &Path)]) -> std::process::Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_aster"));
        command.args(args).current_dir(self.root());
        for (name, value) in env {
            command.env(name, value);
        }
        command.output().unwrap()
    }

    /// The dry-run plan of `aster affected <target> --related`.
    fn plan(&self, target: &str) -> Plan {
        let output = self.aster(&[
            "--json",
            "affected",
            target,
            "--base=HEAD",
            "--related",
            "--dry-run",
        ]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "aster failed: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|error| panic!("invalid JSON ({error}): {stdout}"));
        let mut plan = Plan::default();
        for entry in json["targets"].as_array().into_iter().flatten() {
            let address = entry["address"].as_str().unwrap().to_string();
            if !address.ends_with(&format!(":{target}")) {
                continue;
            }
            let strings = |key: &str| -> Vec<String> {
                entry[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| v.as_str().unwrap().to_string())
                    .collect()
            };
            plan.targets
                .insert(address, (strings("commands"), strings("selection")));
        }
        plan.skipped = json["skipped"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        plan
    }
}

/// Requested targets that run, with their replacement commands and the
/// reasoning, and the targets dropped.
#[derive(Debug, Default)]
struct Plan {
    targets: BTreeMap<String, (Vec<String>, Vec<String>)>,
    skipped: Vec<String>,
}

impl Plan {
    fn commands(&self, address: &str) -> &[String] {
        match self.targets.get(address) {
            Some((commands, _)) => commands,
            None => panic!("{address} is not in the plan: {self:#?}"),
        }
    }

    fn notes(&self, address: &str) -> String {
        match self.targets.get(address) {
            Some((_, notes)) => notes.join("\n"),
            None => panic!("{address} is not in the plan: {self:#?}"),
        }
    }

    fn runs(&self) -> Vec<&str> {
        self.targets.keys().map(String::as_str).collect()
    }
}

const ELIXIR: &[(&str, &str)] = &[
    (
        "shop/mix.exs",
        "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
    ),
    (
        "shop/lib/shop/pricing.ex",
        "defmodule Shop.Pricing do\n  # Sums the items.\n  def sum(items), do: Enum.sum(items)\n\n  def tax(amount), do: amount * 0.2\nend\n",
    ),
    (
        "shop/lib/shop/cart.ex",
        "defmodule Shop.Cart do\n  alias Shop.Pricing\n\n  def total(cart), do: Pricing.sum(cart.items)\n\n  def count(cart), do: length(cart.items)\nend\n",
    ),
    (
        "shop/lib/shop/worker.ex",
        "defmodule Shop.Worker do\n  use GenServer\n\n  def start_link(arg), do: GenServer.start_link(__MODULE__, arg)\n\n  @impl true\n  def handle_call(:ping, _from, state), do: {:reply, :pong, state}\nend\n",
    ),
    (
        "shop/test/shop/cart_test.exs",
        "defmodule Shop.CartTest do\n  use ExUnit.Case\n  alias Shop.Cart\n\n  test \"total\" do\n    assert Cart.total(%{items: [1]}) == 1\n  end\nend\n",
    ),
    (
        "shop/test/shop/tax_test.exs",
        "defmodule Shop.TaxTest do\n  use ExUnit.Case\n\n  test \"tax\" do\n    assert Shop.Pricing.tax(10) == 2.0\n  end\nend\n",
    ),
    (
        "shop/test/shop/worker_test.exs",
        "defmodule Shop.WorkerTest do\n  use ExUnit.Case\n\n  test \"ping\" do\n    {:ok, pid} = Shop.Worker.start_link([])\n    assert GenServer.call(pid, :ping) == :pong\n  end\nend\n",
    ),
];

#[test]
fn elixir_change_selects_the_tests_that_reach_the_function() {
    let ws = Workspace::new(ELIXIR);
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/cart_test.exs"]
    );
    let notes = plan.notes("//shop:test");
    assert!(
        notes.contains("total (shop/lib/shop/cart.ex:4) ← sum (shop/lib/shop/pricing.ex:3)"),
        "{notes}"
    );
}

#[test]
fn comment_only_change_runs_no_tests() {
    let ws = Workspace::new(ELIXIR);
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "# Sums the items.",
        "# Adds them up.",
    );
    let plan = ws.plan("test");
    assert_eq!(plan.skipped, ["//shop:test"]);
    assert!(plan.runs().is_empty(), "{plan:#?}");
}

#[test]
fn alias_change_selects_only_the_functions_that_use_the_module() {
    let ws = Workspace::new(ELIXIR);
    // Reordering an alias changes its line without changing any function.
    ws.edit(
        "shop/lib/shop/cart.ex",
        "  alias Shop.Pricing\n",
        "  alias Shop.Pricing, as: Pricing\n",
    );
    let plan = ws.plan("test");
    // `total` uses Pricing; `count` does not, and nothing else tests Cart.
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/cart_test.exs"]
    );
    let notes = plan.notes("//shop:test");
    assert!(notes.contains("total (shop/lib/shop/cart.ex:4)"), "{notes}");
}

#[test]
fn framework_callback_change_selects_users_of_the_module() {
    let ws = Workspace::new(ELIXIR);
    ws.edit("shop/lib/shop/worker.ex", ":pong, state", ":pang, state");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/worker_test.exs"]
    );
}

/// An Oban worker, a signup that enqueues it, and four tests: one that only
/// checks the job was enqueued, one that performs it with `perform_job`, one
/// that drains the queue, and one that calls `perform` by name.
const OBAN: &[(&str, &str)] = &[
    (
        "shop/mix.exs",
        "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
    ),
    (
        "shop/lib/shop/mailer_job.ex",
        "defmodule Shop.MailerJob do\n  use Oban.Worker, queue: :mail\n\n  @impl Oban.Worker\n  def perform(%Oban.Job{args: args}), do: {:ok, args}\nend\n",
    ),
    (
        "shop/lib/shop/signup.ex",
        "defmodule Shop.Signup do\n  def register(email), do: %{email: email} |> Shop.MailerJob.new() |> Oban.insert()\nend\n",
    ),
    (
        "shop/test/shop/enqueue_test.exs",
        "defmodule Shop.EnqueueTest do\n  use ExUnit.Case\n  use Oban.Testing, repo: Shop.Repo\n\n  test \"enqueues\" do\n    Shop.Signup.register(\"a\")\n    assert_enqueued worker: Shop.MailerJob\n  end\nend\n",
    ),
    (
        "shop/test/shop/perform_test.exs",
        "defmodule Shop.PerformTest do\n  use ExUnit.Case\n  use Oban.Testing, repo: Shop.Repo\n\n  test \"performs\" do\n    assert {:ok, _} = perform_job(Shop.MailerJob, %{})\n  end\nend\n",
    ),
    (
        "shop/test/shop/drain_test.exs",
        "defmodule Shop.DrainTest do\n  use ExUnit.Case\n\n  test \"drains\" do\n    Shop.Signup.register(\"a\")\n    assert %{success: 1} = Oban.drain_queue(queue: :mail)\n  end\nend\n",
    ),
    (
        "shop/test/shop/direct_test.exs",
        "defmodule Shop.DirectTest do\n  use ExUnit.Case\n\n  test \"calls perform\" do\n    assert {:ok, _} = Shop.MailerJob.perform(%Oban.Job{args: %{}})\n  end\nend\n",
    ),
];

#[test]
fn an_oban_perform_runs_for_what_performs_or_drains_the_job_not_for_what_only_enqueues_it() {
    // Without a rule, `perform` is a callback nothing names, so every user
    // of the worker module runs: `register` enqueues the job, so both tests
    // that sign up run, the enqueue-only one included.
    let ws = Workspace::new(OBAN);
    ws.edit(
        "shop/lib/shop/mailer_job.ex",
        "{:ok, args}",
        "{:ok, Map.new(args)}",
    );
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/direct_test.exs test/shop/drain_test.exs test/shop/enqueue_test.exs test/shop/perform_test.exs"]
    );

    // The `oban` pack says what runs `perform`: `perform_job` handed the
    // worker, a queue drain, or a call by name. Enqueueing the job and
    // asserting it was enqueued does not.
    let ws = Workspace::with_config("[affected.related]\npacks = [\"oban\"]\n", OBAN);
    ws.edit(
        "shop/lib/shop/mailer_job.ex",
        "{:ok, args}",
        "{:ok, Map.new(args)}",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/direct_test.exs test/shop/drain_test.exs test/shop/perform_test.exs"]
    );
    let notes = plan.notes("//shop:test");
    assert!(!notes.contains("enqueue_test"), "{notes}");
}

#[test]
fn a_perform_job_handed_the_worker_by_its_caller_still_runs_the_worker() {
    // `perform_job` is made by a helper that takes the worker, and by a test
    // that holds it in `@worker`: neither call names the worker module, so
    // each may run any worker.
    let files: &[(&str, &str)] = &[
        OBAN[0],
        OBAN[1],
        (
            "shop/test/support/worker_case.ex",
            "defmodule Shop.WorkerCase do\n  use Oban.Testing, repo: Shop.Repo\n  def run(worker, args), do: perform_job(worker, args)\nend\n",
        ),
        (
            "shop/test/shop/helper_test.exs",
            "defmodule Shop.HelperTest do\n  use ExUnit.Case\n  import Shop.WorkerCase\n\n  test \"helper\" do\n    assert {:ok, _} = run(Shop.MailerJob, %{})\n  end\nend\n",
        ),
        (
            "shop/test/shop/attr_test.exs",
            "defmodule Shop.AttrTest do\n  use ExUnit.Case\n  @worker Shop.MailerJob\n\n  test \"attr\" do\n    assert {:ok, _} = Oban.Testing.perform_job(@worker, %{})\n  end\nend\n",
        ),
    ];
    let ws = Workspace::with_config("[affected.related]\npacks = [\"oban\"]\n", files);
    ws.edit(
        "shop/lib/shop/mailer_job.ex",
        "{:ok, args}",
        "{:ok, Map.new(args)}",
    );
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/attr_test.exs test/shop/helper_test.exs"]
    );
}

#[test]
fn a_dispatch_rule_written_in_config_narrows_a_callback_like_a_pack() {
    let config = "[affected.related]\n\n[[affected.related.dispatch]]\nbehaviour = \"Oban.Worker\"\ncallbacks = [\"perform\"]\ncallers = [\"perform_job\"]\n";
    let ws = Workspace::with_config(config, OBAN);
    ws.edit(
        "shop/lib/shop/mailer_job.ex",
        "{:ok, args}",
        "{:ok, Map.new(args)}",
    );
    // No runners: the drain test, which never names the worker, is not reached.
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/direct_test.exs test/shop/perform_test.exs"]
    );
}

#[test]
fn an_unknown_dispatch_pack_is_a_config_error() {
    let ws = Workspace::with_config("[affected.related]\npacks = [\"sidekiq\"]\n", OBAN);
    let output = ws.aster(&["affected", "test", "--base=HEAD", "--related", "--dry-run"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unknown pack \"sidekiq\""), "{stderr}");
}

/// A module built with a DSL it `use`s, whose `build` nothing names and
/// calls a helper, a test of another of its functions, and a test of the
/// helper.
const DSL: &[(&str, &str)] = &[
    (
        "shop/mix.exs",
        "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
    ),
    (
        "shop/lib/shop/helper.ex",
        "defmodule Shop.Helper do\n  def h(x), do: x\nend\n",
    ),
    (
        "shop/lib/shop/order.ex",
        "defmodule Shop.Order do\n  use Shop.Dsl\n\n  def build(x), do: Shop.Helper.h(x)\n\n  def total, do: 1\nend\n",
    ),
    (
        "shop/test/shop/order_test.exs",
        "defmodule Shop.OrderTest do\n  use ExUnit.Case\n\n  test \"total\" do\n    assert Shop.Order.total() == 1\n  end\nend\n",
    ),
    (
        "shop/test/shop/helper_test.exs",
        "defmodule Shop.HelperTest do\n  use ExUnit.Case\n\n  test \"h\" do\n    assert Shop.Helper.h(1) == 1\n  end\nend\n",
    ),
];

#[test]
fn a_use_named_inert_in_config_cannot_call_the_unnamed_functions_of_its_module() {
    // `use Shop.Dsl` may inject code that calls `build`, so a change `build`
    // reaches selects every test of `Shop.Order`.
    let ws = Workspace::new(DSL);
    ws.edit("shop/lib/shop/helper.ex", "do: x", "do: x + 0");
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/helper_test.exs test/shop/order_test.exs"]
    );

    // Config says the DSL calls nothing back: `build` is dead code.
    let ws = Workspace::with_config("[affected.related]\ninert_uses = [\"Shop.Dsl\"]\n", DSL);
    ws.edit("shop/lib/shop/helper.ex", "do: x", "do: x + 0");
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/helper_test.exs"]
    );
}

/// An Ecto-style schema that also reads `@primary_key` itself, and a test of
/// each of its functions.
const SCHEMA: &[(&str, &str)] = &[
    (
        "shop/mix.exs",
        "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
    ),
    (
        "shop/lib/shop/item.ex",
        "defmodule Shop.Item do\n  @primary_key false\n\n  def key, do: @primary_key\n\n  def name, do: \"item\"\nend\n",
    ),
    (
        "shop/test/shop/key_test.exs",
        "defmodule Shop.KeyTest do\n  use ExUnit.Case\n\n  test \"key\" do\n    assert Shop.Item.key() == false\n  end\nend\n",
    ),
    (
        "shop/test/shop/name_test.exs",
        "defmodule Shop.NameTest do\n  use ExUnit.Case\n\n  test \"name\" do\n    assert Shop.Item.name() == \"item\"\n  end\nend\n",
    ),
];

#[test]
fn a_compile_attribute_from_a_pack_is_code_of_its_whole_module_even_where_the_module_reads_it() {
    // Without the pack, `@primary_key` reaches only `key`, its reader.
    let ws = Workspace::new(SCHEMA);
    ws.edit(
        "shop/lib/shop/item.ex",
        "@primary_key false",
        "@primary_key {:id, :id, []}",
    );
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/key_test.exs"]
    );

    // The `ecto` pack says Ecto's `schema` macro reads it too, so a change
    // may change every function the schema generates.
    let ws = Workspace::with_config("[affected.related]\npacks = [\"ecto\"]\n", SCHEMA);
    ws.edit(
        "shop/lib/shop/item.ex",
        "@primary_key false",
        "@primary_key {:id, :id, []}",
    );
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/key_test.exs test/shop/name_test.exs"]
    );
}

#[test]
fn a_compile_attribute_written_with_its_at_sign_is_a_config_error() {
    let ws = Workspace::with_config(
        "[affected.related]\ncompile_attributes = [\"@primary_key\"]\n",
        SCHEMA,
    );
    let output = ws.aster(&["affected", "test", "--base=HEAD", "--related", "--dry-run"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("without `@`"), "{stderr}");
}

/// A registry that lists tool modules in a module attribute, a tool whose
/// `run` the registry's callers reach through a value, and a test of each
/// registry function.
const REGISTRY: &[(&str, &str)] = &[
    (
        "shop/mix.exs",
        "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
    ),
    (
        "shop/lib/shop/search_tool.ex",
        "defmodule Shop.SearchTool do\n  @behaviour Shop.Tool\n\n  @impl true\n  def run(query), do: [query]\nend\n",
    ),
    (
        "shop/lib/shop/registry.ex",
        "defmodule Shop.Registry do\n  @tools %{search: Shop.SearchTool}\n\n  def get(key), do: Map.fetch!(@tools, key)\n\n  def count, do: 1\nend\n",
    ),
    (
        "shop/test/shop/get_test.exs",
        "defmodule Shop.GetTest do\n  use ExUnit.Case\n\n  test \"runs\" do\n    assert Shop.Registry.get(:search).run(\"a\") == [\"a\"]\n  end\nend\n",
    ),
    (
        "shop/test/shop/count_test.exs",
        "defmodule Shop.CountTest do\n  use ExUnit.Case\n\n  test \"counts\" do\n    assert Shop.Registry.count() == 1\n  end\nend\n",
    ),
];

#[test]
fn a_module_listed_in_an_attribute_reaches_the_functions_that_read_it_not_the_whole_registry() {
    let ws = Workspace::new(REGISTRY);
    // `run` is a callback nothing names: every user of the tool is reached,
    // and the registry uses it only in `@tools`.
    ws.edit("shop/lib/shop/search_tool.ex", "[query]", "[query, query]");
    let plan = ws.plan("test");
    // `get` reads `@tools`; `count` shares the file and reads nothing.
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/get_test.exs"]
    );
}

/// An allowlist most code goes through, a pipeline built on it, and a test
/// of each, plus a test helper that calls the allowlist.
const HUB: &[(&str, &str)] = &[
    (
        "shop/mix.exs",
        "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
    ),
    (
        "shop/lib/shop/allowlist.ex",
        "defmodule Shop.Allowlist do\n  @keys %{\"order\" => ~w(id total)}\n\n  def keys(type), do: Map.get(@keys, type)\nend\n",
    ),
    (
        "shop/lib/shop/pipeline.ex",
        "defmodule Shop.Pipeline do\n  def ingest(type, event), do: Map.take(event, Shop.Allowlist.keys(type))\nend\n",
    ),
    (
        "shop/test/support/events.ex",
        "defmodule Shop.Events do\n  def keys, do: Shop.Allowlist.keys(\"order\")\nend\n",
    ),
    (
        "shop/test/shop/allowlist_test.exs",
        "defmodule Shop.AllowlistTest do\n  use ExUnit.Case\n\n  test \"keys\" do\n    assert Shop.Allowlist.keys(\"order\") == [\"id\", \"total\"]\n  end\nend\n",
    ),
    (
        "shop/test/shop/helper_test.exs",
        "defmodule Shop.HelperTest do\n  use ExUnit.Case\n\n  test \"helper\" do\n    assert Shop.Events.keys() != []\n  end\nend\n",
    ),
    (
        "shop/test/shop/pipeline_test.exs",
        "defmodule Shop.PipelineTest do\n  use ExUnit.Case\n\n  test \"ingest\" do\n    assert Shop.Pipeline.ingest(\"order\", %{\"id\" => 1}) == %{\"id\" => 1}\n  end\nend\n",
    ),
];

#[test]
fn a_boundary_stops_the_walk_at_a_hub_except_for_the_tests_that_use_it() {
    // Without a boundary, a new allowlist entry reaches the pipeline and its
    // test as well.
    let ws = Workspace::new(HUB);
    ws.edit(
        "shop/lib/shop/allowlist.ex",
        "~w(id total)",
        "~w(id total currency)",
    );
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/allowlist_test.exs test/shop/helper_test.exs test/shop/pipeline_test.exs"]
    );

    // With the allowlist declared a boundary, the walk stops there: the
    // test that uses it, and the one that uses it through a test helper,
    // run; the pipeline's does not.
    let config = "[affected.related]\n\n[[affected.related.boundary]]\nfiles = [\"shop/lib/shop/allowlist.ex\"]\nreason = \"allowlist_test covers every entry\"\n";
    let ws = Workspace::with_config(config, HUB);
    ws.edit(
        "shop/lib/shop/allowlist.ex",
        "~w(id total)",
        "~w(id total currency)",
    );
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/allowlist_test.exs test/shop/helper_test.exs"]
    );

    // A boundary without a reason is a config error.
    let ws = Workspace::with_config(
        "[affected.related]\n\n[[affected.related.boundary]]\nfiles = [\"shop/lib/shop/allowlist.ex\"]\nreason = \"\"\n",
        HUB,
    );
    let output = ws.aster(&["affected", "test", "--base=HEAD", "--related", "--dry-run"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("needs a `reason`"));
}

/// A tool that the registry runs by a name built at run time, a journey test
/// in another project that goes through the registry, and a test that calls
/// the tool directly.
const RUN_TIME_ONLY: &[(&str, &str)] = &[
    (
        "shop/mix.exs",
        "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
    ),
    (
        "shop/lib/shop/registry.ex",
        "defmodule Shop.Registry do\n  def run(key), do: apply(String.to_existing_atom(\"Elixir.Shop.\" <> key), :answer, [])\nend\n",
    ),
    (
        "shop/lib/shop/search_tool.ex",
        "defmodule Shop.SearchTool do\n  def answer, do: \"no results\"\nend\n",
    ),
    (
        "shop/test/shop/search_tool_test.exs",
        "defmodule Shop.SearchToolTest do\n  use ExUnit.Case\n\n  test \"answer\" do\n    assert Shop.SearchTool.answer() == \"no results\"\n  end\nend\n",
    ),
    (
        "web/mix.exs",
        "defmodule Web.MixProject do\n  use Mix.Project\n  def project, do: [app: :web, version: \"0.1.0\", deps: [{:shop, path: \"../shop\"}]]\nend\n",
    ),
    (
        "web/test/web/tools/search_journey_test.exs",
        "defmodule Web.Tools.SearchJourneyTest do\n  use ExUnit.Case\n\n  test \"a search with no match says so\" do\n    assert Shop.Registry.run(\"SearchTool\") == \"no results\"\n  end\nend\n",
    ),
    (
        "web/test/web/home_test.exs",
        "defmodule Web.HomeTest do\n  use ExUnit.Case\n\n  test \"home\" do\n    assert 1 + 1 == 2\n  end\nend\n",
    ),
];

#[test]
fn a_reads_rule_selects_the_tests_that_reach_a_change_only_at_run_time() {
    // The tool's answer changes. The journey test asserts that answer, but
    // reaches the tool through a name the registry builds at run time, so
    // no reference leads from the change to it: only the direct test runs.
    let ws = Workspace::new(RUN_TIME_ONLY);
    ws.edit(
        "shop/lib/shop/search_tool.ex",
        "no results",
        "nothing found",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/search_tool_test.exs"]
    );
    assert!(
        !plan.targets.contains_key("//web:test"),
        "nothing leads to the journey test: {plan:#?}"
    );

    // A rule says the tool journeys read the tools. The same change now
    // also runs the journey test, and no other test of its project.
    let config = "[affected.related]\n\n[[affected.related.reads]]\nfiles = [\"web/test/web/tools/**\"]\npaths = [\"shop/lib/shop/*_tool.ex\"]\nreason = \"tool journeys run tools through the registry, by name\"\n";
    let ws = Workspace::with_config(config, RUN_TIME_ONLY);
    ws.edit(
        "shop/lib/shop/search_tool.ex",
        "no results",
        "nothing found",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/search_tool_test.exs"]
    );
    assert_eq!(
        plan.commands("//web:test"),
        ["mix test test/web/tools/search_journey_test.exs"]
    );

    // `--explain` names the rule, so the selection can be traced to config.
    let explained = ws.aster(&["affected", "test", "--base=HEAD", "--related", "--explain"]);
    let explained = String::from_utf8_lossy(&explained.stdout).to_string();
    assert!(
        explained.contains(
            "shop/lib/shop/search_tool.ex changed ([[affected.related.reads]]: tool journeys run \
             tools through the registry, by name)"
        ),
        "{explained}"
    );

    // A change the rule's paths do not cover selects as before.
    let ws = Workspace::with_config(config, RUN_TIME_ONLY);
    ws.edit(
        "shop/lib/shop/registry.ex",
        "def run(key)",
        "def run(key) when is_binary(key)",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//web:test"),
        ["mix test test/web/tools/search_journey_test.exs"],
        "the journey test names the registry, so a reference selects it"
    );
    assert!(!plan.targets.contains_key("//shop:test"), "{plan:#?}");

    // A rule without a reason, or without paths, is a config error.
    for (broken, says) in [
        (
            config.replace("tool journeys run tools through the registry, by name", ""),
            "needs a `reason`",
        ),
        (
            config.replace("paths = [\"shop/lib/shop/*_tool.ex\"]", "paths = []"),
            "needs `paths`",
        ),
        (
            config.replace("shop/lib/shop/*_tool.ex", "./"),
            "names nothing",
        ),
    ] {
        let ws = Workspace::with_config(&broken, RUN_TIME_ONLY);
        let output = ws.aster(&["affected", "test", "--base=HEAD", "--related", "--dry-run"]);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(says),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn a_reads_rule_in_another_project_keeps_the_owning_projects_full_run() {
    // A data file that no code of its own project names: the project cannot
    // tell which of its tests read it, so they all run.
    let mut files = RUN_TIME_ONLY.to_vec();
    files.push(("shop/priv/answers.json", "{\"none\": \"no results\"}\n"));
    let ws = Workspace::new(&files);
    ws.edit("shop/priv/answers.json", "no results", "nothing found");
    let plan = ws.plan("test");
    // A full run keeps the target's own command, so the plan replaces none.
    assert!(plan.commands("//shop:test").is_empty(), "{plan:#?}");
    assert!(plan
        .notes("//shop:test")
        .contains("shop/priv/answers.json is not named by any source file"));

    // Another project's tests declare that they read it. They now run too,
    // and the owning project still runs in full: a reader elsewhere says
    // nothing about which of the project's own tests read the file.
    let config = "[affected.related]\n\n[[affected.related.reads]]\nfiles = [\"web/test/web/tools/**\"]\npaths = [\"shop/priv\"]\nreason = \"tool journeys compare against the shop's answers\"\n";
    let ws = Workspace::with_config(config, &files);
    ws.edit("shop/priv/answers.json", "no results", "nothing found");
    let plan = ws.plan("test");
    assert!(plan.commands("//shop:test").is_empty(), "{plan:#?}");
    assert!(plan
        .notes("//shop:test")
        .contains("shop/priv/answers.json is not named by any source file"));
    assert_eq!(
        plan.commands("//web:test"),
        ["mix test test/web/tools/search_journey_test.exs"]
    );
}

#[test]
fn graph_source_hubs_ranks_the_files_reached_tests_go_through() {
    let ws = Workspace::new(HUB);
    ws.edit(
        "shop/lib/shop/allowlist.ex",
        "~w(id total)",
        "~w(id total currency)",
    );
    let output = ws.aster(&["--json", "graph", "--source", "--hubs", "2"]);
    assert!(output.status.success(), "{output:?}");
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    let hubs: Vec<(String, u64, bool)> = json["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["file"].as_str().unwrap().to_string(),
                h["tests"].as_u64().unwrap(),
                h["changed"].as_bool().unwrap(),
            )
        })
        .collect();
    // Every test goes through the changed allowlist; one through the
    // pipeline, one through the test helper.
    assert_eq!(hubs[0], ("shop/lib/shop/allowlist.ex".to_string(), 3, true));
    assert_eq!(hubs[1].1, 1);
}

/// A module with a nested module, and a test for each of their functions.
const NESTED: &[(&str, &str)] = &[
    (
        "shop/mix.exs",
        "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
    ),
    (
        "shop/lib/shop/tools.ex",
        "defmodule Shop.Tools do\n  def list, do: [Search.name()]\n\n  def count, do: 2\n\n  defmodule Search do\n    @limit 10\n\n    def name, do: \"search \\#{@limit}\"\n  end\nend\n",
    ),
    (
        "shop/test/shop/list_test.exs",
        "defmodule Shop.ListTest do\n  use ExUnit.Case\n\n  test \"list\" do\n    assert length(Shop.Tools.list()) == 1\n  end\nend\n",
    ),
    (
        "shop/test/shop/count_test.exs",
        "defmodule Shop.CountTest do\n  use ExUnit.Case\n\n  test \"count\" do\n    assert Shop.Tools.count() == 2\n  end\nend\n",
    ),
    (
        "shop/test/shop/search_test.exs",
        "defmodule Shop.SearchTest do\n  use ExUnit.Case\n\n  test \"name\" do\n    assert Shop.Tools.Search.name() =~ \"search\"\n  end\nend\n",
    ),
];

#[test]
fn a_nested_module_body_change_runs_what_reaches_that_module_not_its_whole_file() {
    let ws = Workspace::new(NESTED);
    // The nested module's attribute is code of its body, not of the file.
    ws.edit("shop/lib/shop/tools.ex", "@limit 10", "@limit 20");
    let plan = ws.plan("test");
    // `list` calls into the nested module; `count` only shares its file.
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/list_test.exs test/shop/search_test.exs"]
    );
}

/// A protocol with an implementation beside the struct it is for, a module
/// that only builds the struct, one that prices it through the protocol, one
/// that calls the implementation by its module name, and an implementation of
/// a protocol from outside the workspace.
const PROTOCOL: &[(&str, &str)] = &[
    (
        "shop/mix.exs",
        "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
    ),
    (
        "shop/lib/shop/price.ex",
        "defprotocol Shop.Price do\n  def cost(item)\nend\n",
    ),
    (
        "shop/lib/shop/item.ex",
        "defmodule Shop.Item do\n  defstruct [:name]\nend\n\ndefimpl Shop.Price, for: Shop.Item do\n  def cost(item), do: base(item) + 1\n\n  defp base(item), do: String.length(item.name)\nend\n",
    ),
    (
        "shop/lib/shop/item_text.ex",
        "defimpl String.Chars, for: Shop.Item do\n  def to_string(item), do: item.name\nend\n",
    ),
    (
        "shop/lib/shop/catalog.ex",
        "defmodule Shop.Catalog do\n  alias Shop.Item\n\n  def make(name), do: %Item{name: name}\nend\n",
    ),
    (
        "shop/lib/shop/checkout.ex",
        "defmodule Shop.Checkout do\n  alias Shop.Price\n\n  def total(item), do: Price.cost(item)\nend\n",
    ),
    (
        "shop/lib/shop/direct.ex",
        "defmodule Shop.Direct do\n  alias Shop.Price.Shop.Item, as: ItemPrice\n\n  def total(item), do: ItemPrice.cost(item)\nend\n",
    ),
    (
        "shop/test/shop/catalog_test.exs",
        "defmodule Shop.CatalogTest do\n  use ExUnit.Case\n\n  test \"make\" do\n    assert Shop.Catalog.make(\"a\").name == \"a\"\n  end\nend\n",
    ),
    (
        "shop/test/shop/checkout_test.exs",
        "defmodule Shop.CheckoutTest do\n  use ExUnit.Case\n\n  test \"total\" do\n    assert Shop.Checkout.total(%Shop.Item{name: \"a\"}) == 2\n  end\nend\n",
    ),
    (
        "shop/test/shop/direct_test.exs",
        "defmodule Shop.DirectTest do\n  use ExUnit.Case\n\n  test \"total\" do\n    assert Shop.Direct.total(%Shop.Item{name: \"a\"}) == 2\n  end\nend\n",
    ),
];

#[test]
fn a_protocol_implementation_runs_for_what_calls_the_protocol_not_for_what_mentions_the_type() {
    // Phase 1: the public function. Callers of `Price.cost` and of the
    // implementation module run. The test that only builds an `%Item{}`
    // does not: it never prices one.
    let ws = Workspace::new(PROTOCOL);
    ws.edit("shop/lib/shop/item.ex", "base(item) + 1", "base(item) + 2");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/checkout_test.exs test/shop/direct_test.exs"]
    );

    // Phase 2: a private helper of the implementation is reached through the
    // function that calls it, and is no callback of its own.
    let ws = Workspace::new(PROTOCOL);
    ws.edit("shop/lib/shop/item.ex", "String.length(item.name)", "1");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/checkout_test.exs test/shop/direct_test.exs"]
    );

    // Phase 3: a protocol from outside the workspace has no caller to name,
    // so every user of the type may reach its implementation.
    let ws = Workspace::new(PROTOCOL);
    ws.edit(
        "shop/lib/shop/item_text.ex",
        "item.name",
        "item.name <> \"!\"",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/catalog_test.exs test/shop/checkout_test.exs test/shop/direct_test.exs"]
    );

    // Phase 4: a protocol function nothing calls keeps the wider rule.
    let mut files = PROTOCOL.to_vec();
    files[4].1 = "defmodule Shop.Catalog do\n  alias Shop.Item\n\n  def make(name), do: %Item{name: name}\nend\n";
    files[5].1 = "defmodule Shop.Checkout do\n  def total(item), do: item\nend\n";
    files[6].1 = "defmodule Shop.Direct do\n  def total(item), do: item\nend\n";
    let ws = Workspace::new(&files);
    ws.edit("shop/lib/shop/item.ex", "base(item) + 1", "base(item) + 2");
    let plan = ws.plan("test");
    assert!(
        plan.commands("//shop:test")[0].contains("test/shop/catalog_test.exs"),
        "{plan:#?}"
    );
}

/// A room process with two message clauses, and the modules around it: a
/// supervisor that starts it from a child specification, a report that only
/// names it in a list, a lobby that hands it to a mailbox wrapper, and tests
/// for each.
const ROOMS: &[(&str, &str)] = &[
    (
        "shop/mix.exs",
        "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
    ),
    (
        "shop/lib/shop/room.ex",
        "defmodule Shop.Room do\n  use GenServer\n\n  def start_link(arg), do: GenServer.start_link(__MODULE__, arg)\n\n  @impl true\n  def init(arg), do: {:ok, arg}\n\n  @impl true\n  def handle_call(:join, _from, state), do: {:reply, :joined, state}\n  def handle_call(:leave, _from, state), do: {:reply, :left, state}\nend\n",
    ),
    (
        "shop/lib/shop/room_supervisor.ex",
        "defmodule Shop.RoomSupervisor do\n  def start_room(id) do\n    DynamicSupervisor.start_child(Shop.Sup, %{id: {Shop.Room, id}, start: {Shop.Room, :start_link, [id]}})\n  end\nend\n",
    ),
    (
        "shop/lib/shop/report.ex",
        "defmodule Shop.Report do\n  def processes, do: [Shop.Room]\nend\n",
    ),
    (
        "shop/lib/shop/mailbox.ex",
        "defmodule Shop.Mailbox do\n  def deliver(target, msg), do: GenServer.call(target, msg)\nend\n",
    ),
    (
        "shop/lib/shop/lobby.ex",
        "defmodule Shop.Lobby do\n  def poke, do: Shop.Mailbox.deliver(Shop.Room, :join)\nend\n",
    ),
    (
        "shop/test/shop/join_test.exs",
        "defmodule Shop.JoinTest do\n  use ExUnit.Case\n\n  test \"join\" do\n    {:ok, pid} = Shop.Room.start_link([])\n    assert GenServer.call(pid, :join) == :joined\n  end\nend\n",
    ),
    (
        "shop/test/shop/leave_test.exs",
        "defmodule Shop.LeaveTest do\n  use ExUnit.Case\n\n  test \"leave\" do\n    {:ok, pid} = Shop.Room.start_link([])\n    assert GenServer.call(pid, :leave) == :left\n  end\nend\n",
    ),
    (
        "shop/test/shop/supervisor_test.exs",
        "defmodule Shop.SupervisorTest do\n  use ExUnit.Case\n\n  test \"start\" do\n    assert match?({:ok, _}, Shop.RoomSupervisor.start_room(1))\n  end\nend\n",
    ),
    (
        "shop/test/shop/report_test.exs",
        "defmodule Shop.ReportTest do\n  use ExUnit.Case\n\n  test \"processes\" do\n    assert hd(Shop.Report.processes()) == Shop.Room\n  end\nend\n",
    ),
    (
        "shop/test/shop/lobby_test.exs",
        "defmodule Shop.LobbyTest do\n  use ExUnit.Case\n\n  test \"poke\" do\n    assert Shop.Lobby.poke() == :joined\n  end\nend\n",
    ),
];

#[test]
fn a_room_clause_runs_for_what_sends_its_message_not_for_what_only_starts_or_names_the_room() {
    // Setup: a room with `:join` and `:leave` clauses. The supervisor starts it
    // from a child specification, the report lists it, the lobby hands it to a
    // wrapper that sends, and two tests send each tag themselves.
    //
    // Phase 1: edit the `:join` clause. The test that sends `:join` runs, and
    // so does the lobby test: the lobby gives the room to a function that may
    // send. The supervisor and report tests do not: starting a process or
    // naming it in a list sends nothing. The `:leave` test sends another tag.
    let ws = Workspace::new(ROOMS);
    ws.edit("shop/lib/shop/room.ex", ":joined, state", ":entered, state");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/join_test.exs test/shop/lobby_test.exs"]
    );

    // Phase 2: a dynamic send is not narrowed. A function that applies a
    // computed function to the room may be sending.
    let mut files = ROOMS.to_vec();
    files[3].1 = "defmodule Shop.Report do\n  def processes(fun \\\\ :module_info), do: [Shop.Room, apply(Shop.Room, fun, [])]\nend\n";
    let ws = Workspace::new(&files);
    ws.edit("shop/lib/shop/room.ex", ":joined, state", ":entered, state");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/join_test.exs test/shop/lobby_test.exs test/shop/report_test.exs"]
    );

    // Phase 3: the clause's own direct tests still run when it is edited, and
    // a clause that matches any message is still reached by what starts the
    // room.
    let mut files = ROOMS.to_vec();
    files[1].1 = "defmodule Shop.Room do\n  use GenServer\n\n  def start_link(arg), do: GenServer.start_link(__MODULE__, arg)\n\n  @impl true\n  def init(arg), do: {:ok, arg}\n\n  @impl true\n  def handle_call(msg, _from, state), do: {:reply, msg, state}\nend\n";
    let ws = Workspace::new(&files);
    ws.edit(
        "shop/lib/shop/room.ex",
        "{:reply, msg, state}",
        "{:reply, {:ok, msg}, state}",
    );
    let plan = ws.plan("test");
    let command = &plan.commands("//shop:test")[0];
    assert!(
        command.contains("test/shop/supervisor_test.exs"),
        "{command}"
    );
    assert!(command.contains("test/shop/join_test.exs"), "{command}");
}

/// A GenServer with one clause per message. Each message has a wrapper
/// that sends it and a test that calls the wrapper; a third test sends a
/// message it builds at run time.
const COUNTER: &[(&str, &str)] = &[
    (
        "shop/mix.exs",
        "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
    ),
    (
        "shop/lib/shop/counter.ex",
        r#"defmodule Shop.Counter do
  use GenServer

  @step 1

  def start_link(arg), do: GenServer.start_link(__MODULE__, arg)

  def bump(pid, n), do: GenServer.call(pid, {:bump, n})

  def reset(pid), do: GenServer.call(pid, :reset)

  @impl true
  def init(arg), do: {:ok, arg}

  @impl true
  def handle_call({:bump, n}, _from, state), do: {:reply, :bumped, state + n * @step}

  def handle_call(:reset, _from, _state), do: {:reply, :reset, 0}
end
"#,
    ),
    (
        "shop/test/shop/bump_test.exs",
        "defmodule Shop.BumpTest do\n  use ExUnit.Case\n\n  test \"bump\" do\n    {:ok, pid} = Shop.Counter.start_link(0)\n    assert Shop.Counter.bump(pid, 2) == :bumped\n  end\nend\n",
    ),
    (
        "shop/test/shop/reset_test.exs",
        "defmodule Shop.ResetTest do\n  use ExUnit.Case\n\n  test \"reset\" do\n    {:ok, pid} = Shop.Counter.start_link(0)\n    assert Shop.Counter.reset(pid) == :reset\n  end\nend\n",
    ),
    (
        "shop/test/shop/dynamic_test.exs",
        "defmodule Shop.DynamicTest do\n  use ExUnit.Case\n\n  test \"any message\" do\n    {:ok, pid} = Shop.Counter.start_link(0)\n    message = Enum.random([:reset])\n    assert GenServer.call(pid, message) == :reset\n  end\nend\n",
    ),
];

/// Canonical end-to-end proof for callback-clause dispatch: a message
/// reaches only the clauses its tag can match.
#[test]
fn changing_one_handle_call_clause_selects_only_the_tests_that_send_its_message() {
    // A scratch git repo whose GenServer has two `handle_call` clauses.
    // Phase 1: change the `{:bump, n}` clause. The test that bumps runs,
    // and so does the test sending a message built at run time, since it
    // may be a bump. The test that resets does not: it sends `:reset`.
    let ws = Workspace::new(COUNTER);
    ws.edit(
        "shop/lib/shop/counter.ex",
        ":bumped, state",
        ":added, state",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/bump_test.exs test/shop/dynamic_test.exs"]
    );

    // Phase 2: the same for the `:reset` clause.
    let ws = Workspace::new(COUNTER);
    ws.edit("shop/lib/shop/counter.ex", ":reset, 0}", ":cleared, 0}");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/dynamic_test.exs test/shop/reset_test.exs"]
    );

    // Phase 3: a module attribute reaches the clauses that read it. Only
    // the `{:bump, n}` clause reads `@step`, so the reset test stays out.
    let ws = Workspace::new(COUNTER);
    ws.edit("shop/lib/shop/counter.ex", "@step 1", "@step 2");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/bump_test.exs test/shop/dynamic_test.exs"]
    );

    // Phase 4: a clause that matches every message is reached by every
    // sender.
    let mut files = COUNTER.to_vec();
    files[1].1 = r#"defmodule Shop.Counter do
  use GenServer

  def start_link(arg), do: GenServer.start_link(__MODULE__, arg)

  def bump(pid, n), do: GenServer.call(pid, {:bump, n})

  def reset(pid), do: GenServer.call(pid, :reset)

  @impl true
  def handle_call({:bump, n}, _from, state), do: {:reply, :bumped, state + n}

  def handle_call(other, _from, _state), do: {:reply, other, 0}
end
"#;
    let ws = Workspace::new(&files);
    ws.edit(
        "shop/lib/shop/counter.ex",
        "{:reply, other, 0}",
        "{:reply, :other, 0}",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/bump_test.exs test/shop/dynamic_test.exs test/shop/reset_test.exs"]
    );
}

/// A chat service: a room process, a notifier that messages it, an admin
/// module with one function nothing calls, and one test per module.
const CHAT: &[(&str, &str)] = &[
    (
        "chat/mix.exs",
        "defmodule Chat.MixProject do\n  use Mix.Project\n  def project, do: [app: :chat, version: \"0.1.0\"]\nend\n",
    ),
    (
        "chat/lib/chat/room.ex",
        r#"defmodule Chat.Room do
  use GenServer

  def start_link(arg), do: GenServer.start_link(__MODULE__, arg)

  def notify(pid, note), do: GenServer.cast(pid, {:note, note})

  @impl true
  def init(arg), do: {:ok, arg}

  @impl true
  def handle_cast({:note, note}, state), do: {:noreply, [note | state]}
end
"#,
    ),
    (
        "chat/lib/chat/notifier.ex",
        "defmodule Chat.Notifier do\n  alias Chat.Room\n\n  def ping(pid), do: Room.notify(pid, :ping)\nend\n",
    ),
    (
        "chat/lib/chat/admin.ex",
        "defmodule Chat.Admin do\n  def rename(thread, name), do: Map.put(thread, :name, name)\n\n  # Nothing in the workspace calls this.\n  def archive(thread), do: Map.put(thread, :archived, Chat.Pricing.fee(1))\nend\n",
    ),
    (
        "chat/lib/chat/pricing.ex",
        "defmodule Chat.Pricing do\n  def fee(n), do: n * 2\nend\n",
    ),
    (
        "chat/lib/chat/billing.ex",
        "defmodule Chat.Billing do\n  def charge(n), do: n + Chat.Pricing.fee(n)\nend\n",
    ),
    (
        "chat/test/chat/billing_test.exs",
        "defmodule Chat.BillingTest do\n  use ExUnit.Case\n\n  test \"charge\" do\n    assert Chat.Billing.charge(1) == 3\n  end\nend\n",
    ),
    (
        "chat/test/chat/start_test.exs",
        "defmodule Chat.StartTest do\n  use ExUnit.Case\n\n  test \"a room starts\" do\n    pid = start_supervised!({Chat.Room, []})\n    assert Process.alive?(pid)\n  end\nend\n",
    ),
    (
        "chat/test/chat/notifier_test.exs",
        "defmodule Chat.NotifierTest do\n  use ExUnit.Case\n\n  test \"ping\" do\n    assert Chat.Notifier.ping(self()) == :ok\n  end\nend\n",
    ),
    (
        "chat/test/chat/admin_test.exs",
        "defmodule Chat.AdminTest do\n  use ExUnit.Case\n\n  test \"rename\" do\n    assert Chat.Admin.rename(%{}, \"a\") == %{name: \"a\"}\n  end\nend\n",
    ),
];

/// Canonical end-to-end proof that a definition is followed only by the code
/// that can run it: an `init` callback by what starts the process, and a
/// function nothing calls by nothing.
#[test]
fn a_room_init_runs_for_what_starts_a_room_and_a_function_nobody_calls_runs_for_nothing() {
    // Phase 1: change `Chat.Room.init/1`. A test that starts the room runs,
    // since it names the module in a child specification. The notifier only
    // casts to a room that already runs and starts none, so its test does
    // not, and neither does the admin test.
    let ws = Workspace::new(CHAT);
    ws.edit("chat/lib/chat/room.ex", "{:ok, arg}", "{:ok, [arg]}");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//chat:test"),
        ["mix test test/chat/start_test.exs"]
    );

    // Phase 2: change `Chat.Pricing.fee/1`. `Chat.Admin.archive/1` calls it,
    // but nothing calls `archive`, and the module registers no callbacks, so
    // no test can run it. Only the billing test, which calls `fee` through
    // `charge`, is selected; the admin test merely uses the module.
    let ws = Workspace::new(CHAT);
    ws.edit("chat/lib/chat/pricing.ex", "n * 2", "n * 3");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//chat:test"),
        ["mix test test/chat/billing_test.exs"]
    );

    // Phase 3: a module that registers callbacks keeps the broad rule. The
    // same function in a module with a behaviour is assumed to be called by
    // the framework, so the users of the module run as well.
    let mut files = CHAT.to_vec();
    files[3].1 = "defmodule Chat.Admin do\n  @behaviour Chat.Policy\n\n  def rename(thread, name), do: Map.put(thread, :name, name)\n\n  def archive(thread), do: Map.put(thread, :archived, Chat.Pricing.fee(1))\nend\n";
    let ws = Workspace::new(&files);
    ws.edit("chat/lib/chat/pricing.ex", "n * 2", "n * 3");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//chat:test"),
        ["mix test test/chat/admin_test.exs test/chat/billing_test.exs"]
    );
}

/// Two projects each define `Shop.Fixtures`; the web project depends on the
/// core project and its fixture calls core code, the core fixture does not.
const FIXTURES: &[(&str, &str)] = &[
    (
        "core/mix.exs",
        "defmodule Core.MixProject do\n  use Mix.Project\n  def project, do: [app: :core, version: \"0.1.0\"]\nend\n",
    ),
    (
        "core/lib/shop/orders.ex",
        "defmodule Shop.Orders do\n  def place(n), do: %{placed: n}\nend\n",
    ),
    (
        "core/test/support/fixtures.ex",
        "defmodule Shop.Fixtures do\n  def order, do: %{placed: 0}\nend\n",
    ),
    (
        "core/test/shop/units_test.exs",
        "defmodule Shop.UnitsTest do\n  use ExUnit.Case\n  import Shop.Fixtures\n\n  test \"an order\" do\n    assert order() == %{placed: 0}\n  end\nend\n",
    ),
    (
        "web/mix.exs",
        "defmodule Web.MixProject do\n  use Mix.Project\n  def project, do: [app: :web, version: \"0.1.0\"]\nend\n",
    ),
    ("web/aster.toml", "depends_on = [\"//core\"]\n"),
    (
        "web/test/support/fixtures.ex",
        "defmodule Shop.Fixtures do\n  def order, do: Shop.Orders.place(1)\nend\n",
    ),
    (
        "web/test/shop/checkout_test.exs",
        "defmodule Shop.CheckoutTest do\n  use ExUnit.Case\n  import Shop.Fixtures\n\n  test \"checkout\" do\n    assert order() == %{placed: 1}\n  end\nend\n",
    ),
];

/// Canonical end-to-end proof that a call is followed only into projects that
/// can make it: a core test never runs a fixture from the web project that
/// depends on core, though both define a module of the same name.
#[test]
fn a_core_test_does_not_run_the_web_fixture_that_shares_its_module_name() {
    // Phase 1: change `Shop.Orders.place/1` in core. The web fixture calls
    // it, so the web checkout test runs. The core test imports a
    // `Shop.Fixtures` of its own, which calls nothing of core's.
    let ws = Workspace::new(FIXTURES);
    ws.edit(
        "core/lib/shop/orders.ex",
        "%{placed: n}",
        "%{placed: n + 0}",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//web:test"),
        ["mix test test/shop/checkout_test.exs"]
    );
    assert!(
        !plan.runs().contains(&"//core:test"),
        "the core test must not be selected: {plan:#?}"
    );
}

/// A test that lists the application's modules and checks each one, and the
/// name it checks them by.
fn listing(check: &str) -> Vec<(&'static str, String)> {
    let mut files: Vec<(&str, String)> = ELIXIR.iter().map(|(p, c)| (*p, c.to_string())).collect();
    files.push((
        "shop/test/shop/modules_test.exs",
        format!("defmodule Shop.ModulesTest do\n  use ExUnit.Case\n\n  test \"every module answers\" do\n    {{:ok, modules}} = :application.get_key(:shop, :modules)\n    for module <- modules, do: assert({check})\n  end\nend\n"),
    ));
    files
}

fn workspace(files: &[(&str, String)]) -> Workspace {
    let files: Vec<(&str, &str)> = files.iter().map(|(p, c)| (*p, c.as_str())).collect();
    Workspace::new(&files)
}

#[test]
fn a_test_that_lists_modules_runs_when_a_change_can_alter_what_it_finds() {
    // The lister asks every module for `module_info(:module)`. Editing the
    // body of `tax` changes neither which modules exist nor what that
    // returns, so only the test that calls `tax` runs.
    let ws = workspace(&listing("module.module_info(:module) == module"));
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/tax_test.exs"]
    );

    // A lister that looks for `tax` on each module does see that edit.
    let ws = workspace(&listing(
        "not function_exported?(module, :tax, 1) or module.tax(10) > 0",
    ));
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/modules_test.exs test/shop/tax_test.exs"]
    );
    assert!(plan
        .notes("//shop:test")
        .contains("lists modules at run time"));

    // Code outside every function (where `use` and macros generate
    // functions) can change what any lister finds.
    let ws = workspace(&listing("module.module_info(:module) == module"));
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "defmodule Shop.Pricing do\n",
        "defmodule Shop.Pricing do\n  @moduledoc false\n  use Shop.Hooks\n",
    );
    assert!(ws.plan("test").commands("//shop:test")[0].contains("test/shop/modules_test.exs"));

    // A lister that can call a function by a computed name reaches any edit.
    let ws = workspace(&listing("apply(module, :module_info, [:module]) == module"));
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/modules_test.exs test/shop/tax_test.exs"]
    );
}

#[test]
fn renaming_a_function_a_lister_looks_for_reaches_the_lister() {
    // The lister keeps modules that export `run/1`. Renaming `run` removes
    // the name it looks for, which an edit of the new name alone would not
    // show.
    let files: &[(&str, &str)] = &[
        ELIXIR[0],
        (
            "shop/lib/shop/registry.ex",
            "defmodule Shop.Registry do\n  def plugins do\n    {:ok, modules} = :application.get_key(:shop, :modules)\n    Enum.filter(modules, &function_exported?(&1, :run, 1))\n  end\nend\n",
        ),
        (
            "shop/lib/shop/plugin.ex",
            "defmodule Shop.Plugin do\n  def run(x), do: x\nend\n",
        ),
        (
            "shop/test/shop/registry_test.exs",
            "defmodule Shop.RegistryTest do\n  use ExUnit.Case\n\n  test \"plugins\" do\n    assert Shop.Registry.plugins() != []\n  end\nend\n",
        ),
    ];
    let ws = Workspace::new(files);
    ws.edit("shop/lib/shop/plugin.ex", "def run(x)", "def go(x)");
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/registry_test.exs"]
    );
}

#[test]
fn graph_source_prints_what_a_change_reaches() {
    let ws = Workspace::new(ELIXIR);
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );
    let text = |args: &[&str]| {
        let output = ws.aster(args);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };

    // No range: the working tree.
    let working = text(&["graph", "--source"]);
    assert_eq!(
        working,
        "Source graph for the working tree: 1 changed, 2 reached, 1 in test files\n\
         \nsum (shop/lib/shop/pricing.ex:3)  [shop/lib/shop/pricing.ex:3 changed]\n\
         └─ total (shop/lib/shop/cart.ex:4)  <- refers to `sum`\n   \
         └─ total (shop/test/shop/cart_test.exs:5)  <- refers to `total`  [test]\n"
    );

    ws.git(&["commit", "-qam", "change"]);
    assert!(text(&["graph", "--source"]).contains("0 changed, 0 reached"));
    // A range, a three-dot range and a single ref all name the commit.
    for range in ["HEAD~1..HEAD", "HEAD~1...HEAD", "HEAD~1"] {
        let committed = text(&["graph", "--source", "--commit", range]);
        assert!(
            committed.contains("└─ total (shop/lib/shop/cart.ex:4)"),
            "{range}: {committed}"
        );
    }
    // Filters drop changed files before the graph is built.
    let filtered = text(&[
        "graph",
        "--source",
        "--commit",
        "HEAD~1..HEAD",
        "--ext",
        "ts",
    ]);
    assert!(filtered.contains("0 changed"), "{filtered}");
    let scoped = text(&[
        "graph",
        "--source",
        "--commit",
        "HEAD~1..HEAD",
        "--dir",
        "shop/lib",
    ]);
    assert!(scoped.contains("1 changed"), "{scoped}");

    let json: serde_json::Value = serde_json::from_str(&text(&[
        "--json",
        "graph",
        "--source",
        "--commit",
        "HEAD~1..HEAD",
    ]))
    .unwrap();
    assert_eq!(json["range"], "HEAD~1..HEAD");
    assert_eq!(json["nodes"].as_array().unwrap().len(), 3);
    assert_eq!(json["edges"].as_array().unwrap().len(), 2);
}

#[test]
fn removed_function_selects_the_tests_that_still_name_it() {
    let ws = Workspace::new(ELIXIR);
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "\n  def tax(amount), do: amount * 0.2\n",
        "",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/tax_test.exs"]
    );
}

#[test]
fn manifest_change_runs_the_project_in_full() {
    let ws = Workspace::new(ELIXIR);
    ws.edit("shop/mix.exs", "0.1.0", "0.2.0");
    let plan = ws.plan("test");
    assert!(plan.commands("//shop:test").is_empty());
    assert!(plan
        .notes("//shop:test")
        .contains("shop/mix.exs changed; running in full"));
}

#[test]
fn data_files_select_the_tests_that_name_them_and_prose_selects_nothing() {
    let mut files = ELIXIR.to_vec();
    files.push(("shop/priv/prices.json", "{}\n"));
    files.push(("shop/priv/unused.bin", "x\n"));
    files.push(("shop/NOTES.md", "notes\n"));
    files.push((
        "shop/test/shop/prices_test.exs",
        "defmodule Shop.PricesTest do\n  use ExUnit.Case\n\n  test \"prices\" do\n    assert File.read!(\"priv/prices.json\") == \"{}\\n\"\n  end\nend\n",
    ));
    let ws = Workspace::new(&files);
    ws.write("shop/priv/prices.json", "{\"a\": 1}\n");
    ws.write("shop/NOTES.md", "more notes\n");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/prices_test.exs"]
    );

    // A file nothing names could be read by anything.
    ws.write("shop/priv/unused.bin", "y\n");
    let plan = ws.plan("test");
    assert!(plan.commands("//shop:test").is_empty());
    assert!(plan
        .notes("//shop:test")
        .contains("shop/priv/unused.bin is not named by any source file"));
}

const TYPESCRIPT: &[(&str, &str)] = &[
    (
        "money/package.json",
        r#"{"name":"@shop/money","main":"dist/index.js","scripts":{"test":"vitest run","build":"tsc"}}"#,
    ),
    ("money/src/index.ts", "export * from \"./math\";\nexport * from \"./format\";\n"),
    (
        "money/src/math.ts",
        "export function add(a: number, b: number) {\n  return a + b;\n}\n",
    ),
    (
        "money/src/format.ts",
        "export function format(n: number) {\n  return `$${n}`;\n}\n",
    ),
    (
        "money/src/math.test.ts",
        "import { add } from \"./math\";\nit(\"adds\", () => { expect(add(1, 2)).toBe(3); });\n",
    ),
    (
        "money/src/format.test.ts",
        "import { format } from \"./format\";\nit(\"formats\", () => { expect(format(1)).toBe(\"$1\"); });\n",
    ),
    (
        "cart/package.json",
        r#"{"name":"@shop/cart","dependencies":{"@shop/money":"file:../money"},"scripts":{"test":"vitest run --passWithNoTests","build":"tsc"}}"#,
    ),
    (
        "cart/src/cart.ts",
        "import { add } from \"@shop/money\";\n\nexport const total = (items: number[]) => items.reduce(add, 0);\n\nexport const size = (items: number[]) => items.length;\n",
    ),
    (
        "cart/src/total.test.ts",
        "import { total } from \"./cart\";\nit(\"totals\", () => { expect(total([1])).toBe(1); });\n",
    ),
    (
        "cart/src/size.test.ts",
        "import { size } from \"./cart\";\nit(\"sizes\", () => { expect(size([1])).toBe(1); });\n",
    ),
    (
        "labels/package.json",
        r#"{"name":"@shop/labels","dependencies":{"@shop/money":"file:../money"},"scripts":{"test":"vitest run","build":"tsc"}}"#,
    ),
    (
        "labels/src/label.ts",
        "import { format } from \"@shop/money\";\n\nexport const label = (n: number) => format(n);\n",
    ),
    (
        "labels/src/label.test.ts",
        "import { label } from \"./label\";\nit(\"labels\", () => { expect(label(1)).toBe(\"$1\"); });\n",
    ),
];

#[test]
fn typescript_change_follows_package_imports_into_dependent_projects() {
    let ws = Workspace::new(TYPESCRIPT);
    ws.edit("money/src/math.ts", "return a + b;", "return b + a;");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//money:test"),
        ["npm test -- src/math.test.ts --coverage.enabled=false"]
    );
    // The dependent that calls `add` runs the one test that reaches it; the
    // dependent that only formats is not run at all.
    assert_eq!(
        plan.commands("//cart:test"),
        ["npm test -- src/total.test.ts --coverage.enabled=false"]
    );
    assert_eq!(plan.runs(), ["//cart:test", "//money:test"]);
}

#[test]
fn a_source_file_read_by_path_selects_the_code_that_reads_it() {
    let mut files = TYPESCRIPT.to_vec();
    // Read as text from where the project's tests run, and from beside the
    // test itself.
    files.push((
        "cart/src/bundle.test.ts",
        "import { readFileSync } from \"node:fs\";\nit(\"ships the formatter\", () => { expect(readFileSync(\"../money/src/format.ts\", \"utf8\")).toContain(\"format\"); });\n",
    ));
    files.push((
        "labels/src/copy.test.ts",
        "import { copyFileSync } from \"node:fs\";\nimport { resolve } from \"node:path\";\nit(\"copies\", () => { copyFileSync(resolve(import.meta.dirname, \"../../money/src/format.ts\"), \"out.ts\"); });\n",
    ));
    // Loaded as code: followed by the names it uses, as any import is.
    files.push((
        "labels/src/path.test.ts",
        "import { add } from \"../../money/src/math.ts\";\nvi.mock(\"../../money/src/format.ts\");\nit(\"adds\", async () => { const math = await import(\"../../money/src/math.ts\"); expect(add(1, 2)).toBe(math.add(1, 2)); });\n",
    ));
    let ws = Workspace::new(&files);

    // Not a line of code changes, and the file read is still another file.
    ws.edit(
        "money/src/format.ts",
        "export function format",
        "// Prints an amount.\nexport function format",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//cart:test"),
        ["npm test -- src/bundle.test.ts --coverage.enabled=false"]
    );
    assert_eq!(
        plan.commands("//labels:test"),
        ["npm test -- src/copy.test.ts --coverage.enabled=false"]
    );
    assert!(plan
        .notes("//cart:test")
        .contains("money/src/format.ts changed"));
    assert_eq!(plan.runs(), ["//cart:test", "//labels:test"]);

    // A comment in a file that is only imported changes nothing a test sees.
    let ws = Workspace::new(&files);
    ws.edit(
        "money/src/math.ts",
        "export function add",
        "// Adds.\nexport function add",
    );
    assert!(ws.plan("test").runs().is_empty());
}

#[test]
fn a_directory_named_by_path_selects_on_any_file_beneath_it() {
    let mut files = TYPESCRIPT.to_vec();
    files.push(("money/data/prices/eu.json", "{}\n"));
    files.push(("money/data/fees/eu.json", "{}\n"));
    files.push((
        "cart/src/prices.test.ts",
        "import { readdirSync } from \"node:fs\";\nit(\"has prices\", () => { expect(readdirSync(\"../money/data/prices/\")).not.toEqual([]); });\n",
    ));
    // Code that is not a test names paths where it is deployed.
    files.push((
        "labels/src/paths.ts",
        "export const PRICES = \"../money/data/prices\";\n",
    ));
    files.push((
        "labels/src/paths.test.ts",
        "import { PRICES } from \"./paths\";\nit(\"names prices\", () => { expect(PRICES).toContain(\"prices\"); });\n",
    ));
    // A directory that holds a whole project names the project.
    files.push((
        "libs/tax/package.json",
        r#"{"name":"@shop/tax","scripts":{"test":"vitest run"}}"#,
    ));
    files.push(("libs/tax/rates/eu.json", "{}\n"));
    files.push((
        "libs/tax/src/tax.test.ts",
        "import { readFileSync } from \"node:fs\";\nit(\"has rates\", () => { expect(readFileSync(\"rates/eu.json\", \"utf8\")).toBe(\"{}\\n\"); });\n",
    ));
    files.push((
        "cart/src/layout.test.ts",
        "import { existsSync } from \"node:fs\";\nit(\"has the tax project\", () => { expect(existsSync(\"../libs/tax\")).toBe(true); });\n",
    ));
    let ws = Workspace::new(&files);

    ws.write("money/data/prices/eu.json", "{\"a\": 1}\n");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//cart:test"),
        ["npm test -- src/prices.test.ts --coverage.enabled=false"]
    );
    assert!(plan
        .notes("//cart:test")
        .contains("money/data/prices/eu.json changed"));
    // What the directory's own project does with the file, only its own
    // code could say.
    assert!(plan.commands("//money:test").is_empty());
    assert!(plan
        .notes("//money:test")
        .contains("money/data/prices/eu.json is not named by any source file"));
    assert_eq!(plan.runs(), ["//cart:test", "//money:test"]);

    // A document in the directory is read by the test that names the file.
    let ws = Workspace::new(&files);
    ws.write("money/data/prices/NOTES.md", "notes\n");
    assert!(ws.plan("test").runs().is_empty());
    ws.write("money/data/prices/golden.txt", "1.00\n");
    assert_eq!(
        ws.plan("test").commands("//cart:test"),
        ["npm test -- src/prices.test.ts --coverage.enabled=false"]
    );

    // A file beside the directory is not beneath it.
    let ws = Workspace::new(&files);
    ws.write("money/data/fees/eu.json", "{\"a\": 1}\n");
    assert_eq!(ws.plan("test").runs(), ["//money:test"]);

    let ws = Workspace::new(&files);
    ws.write("libs/tax/rates/eu.json", "{\"a\": 1}\n");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//libs/tax:test"),
        ["npm test -- src/tax.test.ts --coverage.enabled=false"]
    );
    assert_eq!(plan.runs(), ["//libs/tax:test"]);
}

#[test]
fn build_runs_only_where_the_change_is_referenced() {
    let ws = Workspace::new(TYPESCRIPT);
    ws.edit("money/src/format.ts", "`$${n}`", "`USD ${n}`");
    let plan = ws.plan("build");
    assert_eq!(plan.runs(), ["//labels:build", "//money:build"]);
}

#[test]
fn lockfile_change_runs_dependents_in_full() {
    let ws = Workspace::new(TYPESCRIPT);
    ws.edit(
        "money/package.json",
        "\"build\":\"tsc\"",
        "\"build\":\"tsc -b\"",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.runs(),
        ["//cart:test", "//labels:test", "//money:test"]
    );
    assert!(plan.commands("//cart:test").is_empty());
    assert!(plan
        .notes("//cart:test")
        .contains("depends on //money, whose change is not analysed"));
}

#[test]
fn go_change_selects_test_functions_by_name() {
    if skip_without_go() {
        return;
    }
    let ws = Workspace::new(&[
        ("svc/go.mod", "module example.com/svc\n\ngo 1.22\n"),
        (
            "svc/stock/stock.go",
            "package stock\n\ntype Shelf struct{ N int }\n\nfunc Hold(n int) int { return n }\n\nfunc (s Shelf) Count() int { return s.N }\n",
        ),
        (
            "svc/cart/cart.go",
            "package cart\n\nimport \"example.com/svc/stock\"\n\nfunc Reserve(n int) int { return stock.Hold(n) }\n\nfunc Size(items []int) int { return len(items) }\n\ntype Counter interface{ Count() int }\n\nfunc Tally(c Counter) int { return c.Count() }\n",
        ),
        (
            "svc/cart/cart_test.go",
            "package cart\n\nimport \"testing\"\n\nfunc TestReserve(t *testing.T) { Reserve(1) }\n\nfunc TestSize(t *testing.T) { Size(nil) }\n\nfunc TestTally(t *testing.T) { Tally(nil) }\n",
        ),
    ]);
    ws.edit("svc/stock/stock.go", "{ return n }", "{ return n + 0 }");
    assert_eq!(
        ws.plan("test").commands("//svc:test"),
        ["go test -run '^(TestReserve)$' ./cart"]
    );

    // A method is reached through an interface, without naming its package.
    ws.git(&["checkout", "-q", "."]);
    ws.edit("svc/stock/stock.go", "{ return s.N }", "{ return s.N + 0 }");
    assert_eq!(
        ws.plan("test").commands("//svc:test"),
        ["go test -run '^(TestTally)$' ./cart"]
    );
}

/// Issue 241: `init` and `TestMain` are callbacks nothing names. Go tests
/// live in `_test.go` of the same package directory, so they are not
/// importers of their own unit. The module is nested so a later plan does
/// not treat the workspace-root `.aster` cache as a project change.
#[test]
fn go_init_change_selects_the_packages_own_external_tests() {
    if skip_without_go() {
        return;
    }
    let util = [
        ("m/go.mod", "module example.com/m\n\ngo 1.22\n"),
        (
            "m/lib/util/init.go",
            "package util\n\nvar Registry = map[string]int{}\n\nfunc init() { Registry[\"a\"] = 1 }\n\nfunc Hold(n int) int { return n }\n",
        ),
        (
            "m/lib/util/util_test.go",
            "package util_test\n\nimport (\n\t\"testing\"\n\n\t\"example.com/m/lib/util\"\n)\n\nfunc TestRegistry(t *testing.T) {\n\tif util.Registry[\"a\"] != 1 {\n\t\tt.Fatal(util.Registry[\"a\"])\n\t}\n}\n",
        ),
        (
            "m/lib/util/local_test.go",
            "package util\n\nimport \"testing\"\n\nfunc TestLocal(t *testing.T) {\n\tif Registry[\"a\"] != 1 {\n\t\tt.Fatal(Registry[\"a\"])\n\t}\n}\n\nfunc TestUnused(t *testing.T) {}\n\nfunc TestHold(t *testing.T) { Hold(1) }\n\nfunc TestMain(m *testing.M) { m.Run() }\n",
        ),
    ];
    let app = [
        (
            "m/app/app.go",
            "package app\n\nimport \"example.com/m/lib/util\"\n\nfunc Run() int { return util.Registry[\"a\"] }\n",
        ),
        (
            "m/app/app_test.go",
            "package app\n\nimport \"testing\"\n\nfunc TestRun(t *testing.T) { Run() }\n",
        ),
    ];
    let mut with_app = util.to_vec();
    with_app.extend(app);
    let ws = Workspace::new(&with_app);
    ws.edit("m/lib/util/init.go", "= 1 }", "= 2 }");
    assert_eq!(
        ws.plan("test").commands("//m:test"),
        ["go test -run '^(TestHold|TestLocal|TestRegistry|TestRun|TestUnused)$' ./app ./lib/util"]
    );

    // A named function still reaches only the tests that name it.
    ws.git(&["checkout", "-q", "."]);
    ws.edit("m/lib/util/init.go", "{ return n }", "{ return n + 0 }");
    assert_eq!(
        ws.plan("test").commands("//m:test"),
        ["go test -run '^(TestHold)$' ./lib/util"]
    );

    // `TestMain` is a callback in a test file. It reaches the package's
    // tests, not production importers.
    ws.git(&["checkout", "-q", "."]);
    ws.edit("m/lib/util/local_test.go", "{ m.Run() }", "{ m.Run(); }");
    assert_eq!(
        ws.plan("test").commands("//m:test"),
        ["go test -run '^(TestHold|TestLocal|TestRegistry|TestUnused)$' ./lib/util"]
    );

    // Nothing imports the package: selection must not fall back to full.
    let alone = Workspace::new(&util);
    alone.edit("m/lib/util/init.go", "= 1 }", "= 2 }");
    let plan = alone.plan("test");
    assert_eq!(
        plan.commands("//m:test"),
        ["go test -run '^(TestHold|TestLocal|TestRegistry|TestUnused)$' ./lib/util"]
    );
    assert!(!plan.notes("//m:test").contains("reaches no test"));
}

#[test]
fn go_names_are_told_apart_by_package_and_receiver() {
    if skip_without_go() {
        return;
    }
    let ws = Workspace::new(&[
        ("svc/go.mod", "module example.com/svc\n\ngo 1.22\n"),
        (
            "svc/box/box.go",
            "package box\n\nimport \"errors\"\n\ntype Lid struct{}\n\ntype Base struct{}\n\nfunc New() int { return 1 }\n\nfunc Fail() error { return errors.New(\"x\") }\n\nfunc (l *Lid) Close() int { return 1 }\n\nfunc (b *Base) Close() int { return 2 }\n\nfunc Shut(l *Lid) int { return l.Close() }\n\nfunc Rest(b *Base) int { return b.Close() }\n",
        ),
        (
            "svc/box/box_test.go",
            "package box\n\nimport \"testing\"\n\nfunc TestNew(t *testing.T) { New() }\n\nfunc TestFail(t *testing.T) { Fail() }\n\nfunc TestShut(t *testing.T) { Shut(nil) }\n\nfunc TestRest(t *testing.T) { Rest(nil) }\n",
        ),
    ]);
    // `errors.New` is another package's function, not this one's `New`.
    ws.edit(
        "svc/box/box.go",
        "{ return 1 }\n\nfunc Fail",
        "{ return 3 }\n\nfunc Fail",
    );
    assert_eq!(
        ws.plan("test").commands("//svc:test"),
        ["go test -run '^(TestNew)$' ./box"]
    );

    // `b.Close()` on a `*Base` cannot be `Lid`'s method.
    ws.git(&["checkout", "-q", "."]);
    ws.edit(
        "svc/box/box.go",
        "Close() int { return 1 }",
        "Close() int { return 4 }",
    );
    assert_eq!(
        ws.plan("test").commands("//svc:test"),
        ["go test -run '^(TestShut)$' ./box"]
    );
}

/// A Go module where a change to `stock` reaches a test in `cart`, a test
/// in `devtool`, a package whose every file needs the `devtool` build tag,
/// and a failing test in `_old`, a directory `./...` does not match.
/// `go test ./...` skips `devtool` and `_old`; naming `devtool` fails the
/// run with "build constraints exclude all Go files". Each test records that
/// it ran in a file at the module root.
const GO_WITH_TAGGED_PACKAGE: &[(&str, &str)] = &[
    ("svc/go.mod", "module example.com/svc\n\ngo 1.21\n"),
    (
        "svc/stock/stock.go",
        "package stock\n\nfunc Hold(n int) int { return n }\n",
    ),
    (
        "svc/cart/cart_test.go",
        "package cart\n\nimport (\n\t\"os\"\n\t\"testing\"\n\n\t\"example.com/svc/stock\"\n)\n\nfunc TestReserve(t *testing.T) {\n\tstock.Hold(1)\n\tos.WriteFile(\"../ran-cart\", nil, 0o644)\n}\n",
    ),
    (
        "svc/devtool/main.go",
        "//go:build devtool\n\npackage main\n\nimport \"example.com/svc/stock\"\n\nfunc main() { stock.Hold(2) }\n",
    ),
    (
        "svc/_old/old_test.go",
        "package old\n\nimport (\n\t\"testing\"\n\n\t\"example.com/svc/stock\"\n)\n\nfunc TestRetired(t *testing.T) {\n\tstock.Hold(4)\n\tt.Fatal(\"retired code is not built\")\n}\n",
    ),
    (
        "svc/devtool/main_test.go",
        "//go:build devtool\n\npackage main\n\nimport (\n\t\"os\"\n\t\"testing\"\n\n\t\"example.com/svc/stock\"\n)\n\nfunc TestDevHold(t *testing.T) {\n\tstock.Hold(3)\n\tos.WriteFile(\"../ran-devtool\", nil, 0o644)\n}\n",
    ),
];

#[test]
fn go_setup_boundary_preserves_shell_package_globs() {
    if skip_without_go() {
        return;
    }
    // A real delegated shell expands ./c* to ./cart before invoking Aster.
    // Quoting that token during deferred planning instead sends Go ./c*.
    let command = "bash -ec 'source setup.sh; aster exec-go-test -- -count=1 ./c*'";
    let config = format!(
        "[targets.deps]\ncommand = \"true\"\n[targets.test]\ncommand = {}\n",
        serde_json::to_string(command).unwrap()
    );
    let setup = format!(
        "export PATH={}:\"$PATH\"\ntrap 'touch cleanup-ran' EXIT\n",
        shell_words::quote(
            Path::new(env!("CARGO_BIN_EXE_aster"))
                .parent()
                .unwrap()
                .to_str()
                .unwrap()
        )
    );
    let mut files = GO_WITH_TAGGED_PACKAGE.to_vec();
    files.extend([
        ("svc/aster.toml", config.as_str()),
        ("svc/setup.sh", setup.as_str()),
    ]);
    let ws = Workspace::new(&files);
    ws.edit("svc/stock/stock.go", "{ return n }", "{ return n + 0 }");
    // Planning must preserve the original shell syntax, not serialize argv.
    assert!(ws.plan("test").commands("//svc:test").is_empty());
    let output = ws.aster(&["affected", "test", "--base=HEAD", "--related"]);
    assert!(output.status.success(), "{output:?}");
    assert!(ws.root().join("svc/ran-cart").exists());
    assert!(!ws.root().join("svc/ran-devtool").exists());
    assert!(ws.root().join("svc/cleanup-ran").exists());
}

/// Real Aster -> owning setup shell -> external Go; unrelated failure is
/// the negative control against accidentally accepting a full-suite fallback.
#[test]
fn go_setup_boundary_selects_after_exports_and_preserves_cleanup() {
    if skip_without_go() {
        return;
    }
    for (setup, inherited, tagged) in [
        ("export GOFLAGS=-tags=$DEV_TAGS", "", true),
        ("unset GOFLAGS", "-tags=devtool", false),
    ] {
        let command = "bash -ec 'source setup.sh; aster exec-go-test -- -count=1 ./...'";
        let config = format!(
            "[targets.deps]\ncommand = \"true\"\n[targets.test]\ncommand = {}\n",
            serde_json::to_string(command).unwrap()
        );
        let setup = format!("touch setup-ran\ntrap 'touch cleanup-ran' EXIT\n{setup}\n# A shell function must not intercept the explicitly external Go boundary.\ngo() {{ return 91; }}\nmkdir -p elsewhere\ncd elsewhere\ncd ..\n");
        let mut files = GO_WITH_TAGGED_PACKAGE.to_vec();
        files.extend([
            ("svc/aster.toml", config.as_str()),
            ("svc/setup.sh", setup.as_str()),
            ("svc/cart/unrelated_test.go", "package cart\nimport \"testing\"\nfunc TestUnrelated(t *testing.T) { t.Fatal(\"full suite must not run\") }\n"),
        ]);
        let ws = Workspace::new(&files);
        ws.edit("svc/stock/stock.go", "{ return n }", "{ return n + 0 }");
        let run = |dry| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_aster"));
            cmd.current_dir(ws.root())
                .env("DEV_TAGS", "devtool")
                .env("GOFLAGS", inherited)
                .args(["--json", "affected", "test", "--base=HEAD", "--related"]);
            if dry {
                cmd.arg("--dry-run");
            }
            cmd.output().unwrap()
        };
        // Planning records a deferred payload, without executing setup or Go tests.
        let plan = run(true);
        assert!(plan.status.success(), "{plan:?}");
        assert!(String::from_utf8_lossy(&plan.stdout).contains("exec-go-test"));
        assert!(!ws.root().join("svc/setup-ran").exists());
        // Runtime selection observes the exports (including removal), and the
        // shell waits for the external process before performing cleanup.
        let output = run(false);
        assert!(output.status.success(), "{output:?}");
        assert!(ws.root().join("svc/setup-ran").exists());
        assert!(ws.root().join("svc/cleanup-ran").exists());
        assert!(ws.root().join("svc/ran-cart").exists());
        assert_eq!(ws.root().join("svc/ran-devtool").exists(), tagged);

        // With no related payload the explicit boundary runs the full suite:
        // the unrelated failure proves the narrowed run above was selective.
        let control = Command::new(env!("CARGO_BIN_EXE_aster"))
            .current_dir(ws.root().join("svc"))
            .args(["exec-go-test", "--", "-count=1", "./..."])
            .output()
            .unwrap();
        assert!(!control.status.success());
        assert!(String::from_utf8_lossy(&control.stdout).contains("full suite must not run"));
    }
}

#[test]
fn go_setup_boundary_uses_runtime_cwd_for_package_selection() {
    if skip_without_go() {
        return;
    }
    let ws = Workspace::new(GO_WITH_TAGGED_PACKAGE);
    let selection = serde_json::to_string(&vec![(
        ws.root().join("svc/cart/cart_test.go"),
        vec!["TestReserve"],
    )])
    .unwrap();
    // The shell changes cwd after Aster has recorded absolute selected files.
    let script = format!(
        "cd svc/cart; trap 'touch cleanup-ran' EXIT; {} exec-go-test --selection {} -- -count=1 .",
        shell_words::quote(env!("CARGO_BIN_EXE_aster")),
        shell_words::quote(&selection)
    );
    let output = Command::new("bash")
        .args(["-ec", &script])
        .current_dir(ws.root())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(ws.root().join("svc/ran-cart").exists());
    assert!(ws.root().join("svc/cart/cleanup-ran").exists());
    assert!(String::from_utf8_lossy(&output.stderr).contains("-run"));
}

#[test]
fn go_setup_boundary_unknown_context_runs_full_and_cleans_up_on_failure() {
    let command = "bash -ec 'source setup.sh; aster exec-go-test -- -count=1 ./...'";
    let config = format!(
        "[targets.deps]\ncommand = \"true\"\n[targets.test]\ncommand = {}\n",
        serde_json::to_string(command).unwrap()
    );
    let mut files = GO_WITH_TAGGED_PACKAGE.to_vec();
    files.extend([
        ("svc/aster.toml", config.as_str()),
        ("svc/setup.sh", "export PATH=\"$PWD/bin:$PATH\"\ntrap 'touch cleanup-ran' EXIT\n"),
        // Unknown go-list result must preserve the full invocation, not drop tests.
        ("svc/bin/go", "#!/bin/sh\nif [ \"$1\" = list ]; then exit 1; fi\nprintf '%s\\n' \"$@\" > executed-args\nexit 23\n"),
    ]);
    let ws = Workspace::new(&files);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            ws.root().join("svc/bin/go"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    ws.git(&["add", "."]);
    ws.git(&["commit", "--allow-empty", "-qm", "executable probe"]);
    ws.edit("svc/stock/stock.go", "{ return n }", "{ return n + 0 }");
    let output = ws.aster(&["affected", "test", "--base=HEAD", "--related"]);
    assert!(!output.status.success());
    assert_eq!(
        fs::read_to_string(ws.root().join("svc/executed-args")).unwrap(),
        "test\n-count=1\n./...\n"
    );
    assert!(ws.root().join("svc/cleanup-ran").exists());
}

#[test]
fn go_related_run_names_only_packages_go_test_builds() {
    if skip_without_go() {
        return;
    }
    // Setup: `go test ./...`, the default Go test target, over a module with
    // a tag-gated package. `deps` is stubbed so the run needs no network.
    let mut files = GO_WITH_TAGGED_PACKAGE.to_vec();
    files.push((
        "svc/aster.toml",
        "[targets.deps]\ncommand = \"true\"\n\n[targets.test]\ncommand = \"go test ./...\"\n",
    ));
    let ws = Workspace::new(&files);

    // The change reaches tests in `cart`, `devtool` and `_old`.
    ws.edit("svc/stock/stock.go", "{ return n }", "{ return n + 0 }");

    // The narrowed command names only `cart`: `devtool` has no Go files
    // under the command's build context and `./...` does not match `_old`,
    // so `go test ./...` would not run their tests either.
    assert_eq!(
        ws.plan("test").commands("//svc:test"),
        ["go test -run '^(TestReserve)$' ./cart"]
    );

    // The real run crosses into `go test` and passes, and the related test
    // in the buildable package ran.
    let output = ws.aster(&["affected", "test", "--base=HEAD", "--related"]);
    assert!(
        output.status.success(),
        "aster failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        ws.root().join("svc/ran-cart").exists(),
        "TestReserve did not run"
    );
    assert!(!ws.root().join("svc/ran-devtool").exists());

    // With the tag on the command, `devtool` builds, so its test is
    // selected and runs too.
    ws.write(
        "svc/aster.toml",
        "[targets.deps]\ncommand = \"true\"\n\n[targets.test]\ncommand = \"go test -tags devtool ./...\"\n",
    );
    ws.git(&["add", "svc/aster.toml"]);
    ws.git(&["commit", "-q", "-m", "tag the test target"]);
    // `stock.go` is still changed against the new HEAD.
    fs::remove_file(ws.root().join("svc/ran-cart")).unwrap();
    assert_eq!(
        ws.plan("test").commands("//svc:test"),
        ["go test -tags devtool -run '^(TestDevHold|TestReserve)$' ./cart ./devtool"]
    );
    let output = ws.aster(&["affected", "test", "--base=HEAD", "--related"]);
    assert!(
        output.status.success(),
        "aster failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        ws.root().join("svc/ran-cart").exists(),
        "TestReserve did not run"
    );
    assert!(
        ws.root().join("svc/ran-devtool").exists(),
        "TestDevHold did not run"
    );

    // A one-liner that exports the tag before the test command hides it
    // from Aster. `go list` without the tag would cut `devtool`, so the
    // target runs as written instead of dropping a test the script runs.
    ws.write(
        "svc/aster.toml",
        "[targets.deps]\ncommand = \"true\"\n\n[targets.test]\ncommand = \"bash -c 'export GOFLAGS=-tags=devtool; go test ./...'\"\n",
    );
    ws.git(&["add", "svc/aster.toml"]);
    ws.git(&["commit", "-q", "-m", "export the tag"]);
    fs::remove_file(ws.root().join("svc/ran-cart")).unwrap();
    fs::remove_file(ws.root().join("svc/ran-devtool")).unwrap();
    assert!(ws.plan("test").commands("//svc:test").is_empty());
    assert!(ws
        .plan("test")
        .notes("//svc:test")
        .contains("could not be narrowed"));
    let output = ws.aster(&["affected", "test", "--base=HEAD", "--related"]);
    assert!(
        output.status.success(),
        "aster failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        ws.root().join("svc/ran-cart").exists(),
        "TestReserve did not run"
    );
    assert!(
        ws.root().join("svc/ran-devtool").exists(),
        "TestDevHold did not run"
    );
}

/// Inverse hidden context: the parent builds devtool, but the target removes
/// the tag. Naming the package based on the parent would fail the real run.
#[test]
fn go_related_run_preserves_hidden_environment_removal() {
    go_related_dynamic_context_cases(&[(
        "bash -c 'unset GOFLAGS; go test ./...'",
        "GOFLAGS",
        "-tags=devtool",
        false,
    )]);
}

/// Shell expansion belongs to the target shell, not the go-list subprocess.
#[test]
fn go_related_run_preserves_inherited_variable_expansion() {
    go_related_dynamic_context_cases(&[
        (
            "bash -c 'go test -tags \"$DEV_TAGS\" ./...'",
            "DEV_TAGS",
            "devtool",
            true,
        ),
        (
            "bash -c 'GOFLAGS=-tags=$DEV_TAGS go test ./...'",
            "DEV_TAGS",
            "devtool",
            true,
        ),
    ]);
}

fn go_related_dynamic_context_cases(cases: &[(&str, &str, &str, bool)]) {
    if skip_without_go() {
        return;
    }
    for &(command, key, value, devtool_runs) in cases {
        // Real git workspace and production Aster process; environment is
        // scoped to each child, never mutated in the parallel test process.
        let config = format!(
            "[targets.deps]\ncommand = \"true\"\n\n[targets.test]\ncommand = {}\n",
            serde_json::to_string(command).unwrap()
        );
        let mut files = GO_WITH_TAGGED_PACKAGE.to_vec();
        files.push(("svc/aster.toml", &config));
        let ws = Workspace::new(&files);
        ws.edit("svc/stock/stock.go", "{ return n }", "{ return n + 0 }");
        let run = |dry: bool| {
            let mut child = Command::new(env!("CARGO_BIN_EXE_aster"));
            child
                .current_dir(ws.root())
                .env_remove("GOFLAGS")
                .env(key, value);
            child.args(["--json", "affected", "test", "--base=HEAD", "--related"]);
            if dry {
                child.arg("--dry-run");
            }
            child.output().unwrap()
        };
        // Planning cannot prove the effective context: preserve the target.
        let plan = run(true);
        assert!(plan.status.success(), "{plan:?}");
        let json: Value = serde_json::from_slice(&plan.stdout).unwrap();
        let target = json["targets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["address"] == "//svc:test")
            .unwrap();
        assert!(
            target["commands"].as_array().is_none_or(|c| c.is_empty()),
            "{command}: {target}"
        );
        // Cross Aster -> shell -> real Go and observe which tests ran.
        let output = run(false);
        assert!(output.status.success(), "{command}: {output:?}");
        assert!(ws.root().join("svc/ran-cart").exists());
        assert_eq!(ws.root().join("svc/ran-devtool").exists(), devtool_runs);
    }
}

#[test]
fn a_method_reaches_only_the_tests_that_load_its_file() {
    let ws = Workspace::new(&[
        (
            "post/package.json",
            r#"{"name":"post","scripts":{"test":"vitest run"}}"#,
        ),
        (
            "post/src/mail.ts",
            "export class Mail {\n  send(text: string) {\n    return `mail:${text}`;\n  }\n}\n",
        ),
        (
            "post/src/sms.ts",
            "export class Sms {\n  send(text: string) {\n    return `sms:${text}`;\n  }\n}\n",
        ),
        // Calls `send` on whatever it is handed.
        (
            "post/src/notify.ts",
            "import path from \"node:path\";\n\nexport function notify(channel: { send(text: string): string }, parts: string[]) {\n  return channel.send(path.join(...parts) + [\"a\"].join(\"\"));\n}\n",
        ),
        (
            "post/src/mail.test.ts",
            "import { Mail } from \"./mail\";\nit(\"mails\", () => { expect(new Mail().send(\"x\")).toBe(\"mail:x\"); });\n",
        ),
        (
            "post/src/sms.test.ts",
            "import { Sms } from \"./sms\";\nit(\"texts\", () => { expect(new Sms().send(\"x\")).toBe(\"sms:x\"); });\n",
        ),
        (
            "post/src/notify-mail.test.ts",
            "import { Mail } from \"./mail\";\nimport { notify } from \"./notify\";\nit(\"notifies\", () => { notify(new Mail(), [\"x\"]); });\n",
        ),
        (
            "post/src/notify-sms.test.ts",
            "import { Sms } from \"./sms\";\nimport { notify } from \"./notify\";\nit(\"notifies\", () => { notify(new Sms(), [\"x\"]); });\n",
        ),
        // Loads a file whose name is computed: it may load `mail.ts`.
        (
            "post/src/plugin.test.ts",
            "import { notify } from \"./notify\";\nit(\"loads\", async () => { const m = await import(process.env.CHANNEL!); notify(new m.default(), [\"x\"]); });\n",
        ),
    ]);
    ws.edit("post/src/mail.ts", "`mail:${text}`", "`mail: ${text}`");
    // `sms.test.ts` and `notify-sms.test.ts` call a `send` too, but never
    // load `mail.ts`.
    assert_eq!(
        ws.plan("test").commands("//post:test"),
        ["npm test -- src/mail.test.ts src/notify-mail.test.ts src/plugin.test.ts --coverage.enabled=false"]
    );
}

#[test]
fn a_change_that_reaches_a_setup_file_runs_every_test() {
    let ws = Workspace::new(&[
        (
            "post/package.json",
            r#"{"name":"post","scripts":{"test":"vitest run"}}"#,
        ),
        (
            "post/vitest.config.ts",
            "export default { test: { setupFiles: [\"./test/setup.ts\"] } };\n",
        ),
        (
            "post/src/clock.ts",
            "export function now() {\n  return 1;\n}\n\nexport function later() {\n  return 2;\n}\n",
        ),
        // Runs before every test, none of which imports it.
        (
            "post/test/setup.ts",
            "import { now } from \"../src/clock\";\n\nglobalThis.started = now();\n",
        ),
        (
            "post/src/clock.test.ts",
            "import { later, now } from \"./clock\";\nit(\"now\", () => { expect(now()).toBe(1); });\nit(\"later\", () => { expect(later()).toBe(2); });\n",
        ),
        (
            "post/src/other.test.ts",
            "it(\"reads the start\", () => { expect(globalThis.started).toBe(1); });\n",
        ),
    ]);
    // The setup file does not use `later`.
    ws.edit("post/src/clock.ts", "return 2", "return 3");
    assert_eq!(
        ws.plan("test").commands("//post:test"),
        ["npm test -- src/clock.test.ts --coverage.enabled=false"]
    );

    ws.git(&["checkout", "-q", "."]);
    ws.edit("post/src/clock.ts", "return 1", "return 0");
    let plan = ws.plan("test");
    // No narrowed command: the target runs as written.
    assert!(plan.commands("//post:test").is_empty());
    assert!(
        plan.notes("//post:test")
            .contains("post/test/setup.ts is loaded before every test"),
        "{}",
        plan.notes("//post:test")
    );
}

const RUST: &[(&str, &str)] = &[
    (
        "shop/Cargo.toml",
        "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    ),
    ("shop/src/lib.rs", "pub mod cart;\npub mod pricing;\n"),
    (
        "shop/src/pricing.rs",
        "pub fn sum(items: &[u32]) -> u32 {\n    items.iter().sum()\n}\n\npub fn tax(amount: u32) -> u32 {\n    amount / 5\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn sums() {\n        assert_eq!(sum(&[1, 2]), 3);\n    }\n\n    #[test]\n    fn taxes() {\n        assert_eq!(tax(10), 2);\n    }\n}\n",
    ),
    (
        "shop/src/cart.rs",
        "use crate::pricing;\nuse std::fmt;\n\npub struct Cart {\n    pub items: Vec<u32>,\n}\n\nimpl Cart {\n    pub fn total(&self) -> u32 {\n        pricing::sum(&self.items)\n    }\n\n    pub fn count(&self) -> usize {\n        self.items.len()\n    }\n}\n\nimpl fmt::Display for Cart {\n    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {\n        write!(f, \"cart of {}\", self.count())\n    }\n}\n\n#[cfg(test)]\nmod tests {\n    use super::Cart;\n\n    #[test]\n    fn totals() {\n        let cart = Cart { items: vec![1, 2] };\n        assert_eq!(cart.total(), 3);\n    }\n\n    #[test]\n    fn counts() {\n        let cart = Cart { items: vec![1] };\n        assert_eq!(cart.count(), 1);\n    }\n}\n",
    ),
    (
        "shop/tests/api.rs",
        "use shop::cart::Cart;\n\n#[test]\nfn total_of_a_cart() {\n    assert_eq!(Cart { items: vec![4] }.total(), 4);\n}\n\n#[test]\nfn shown() {\n    assert_eq!(Cart { items: vec![] }.to_string(), \"cart of 0\");\n}\n",
    ),
];

#[test]
fn rust_change_selects_the_tests_that_reach_the_function() {
    let ws = Workspace::new(RUST);
    ws.edit(
        "shop/src/pricing.rs",
        "items.iter().sum()",
        "items.iter().sum::<u32>() + 0",
    );
    let plan = ws.plan("test");
    // `Cart::total` calls `pricing::sum`; its tests beside it and in the
    // integration test follow. Doctests are not analysed, so they run.
    assert_eq!(
        plan.commands("//shop:test"),
        [
            "cargo test --lib -- --exact cart::tests::totals pricing::tests::sums",
            "cargo test --test api -- --exact total_of_a_cart",
            "cargo test --doc",
        ]
    );

    ws.git(&["checkout", "-q", "."]);
    ws.edit("shop/src/pricing.rs", "amount / 5", "amount / 4");
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        [
            "cargo test --lib -- --exact pricing::tests::taxes",
            "cargo test --doc"
        ]
    );
}

#[test]
fn rust_tests_beside_the_code_are_test_code() {
    let ws = Workspace::new(RUST);
    // A change to one test runs that test, not the users of the file.
    ws.edit(
        "shop/src/cart.rs",
        "assert_eq!(cart.count(), 1);",
        "assert_eq!(1, cart.count());",
    );
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        [
            "cargo test --lib -- --exact cart::tests::counts",
            "cargo test --doc"
        ]
    );
}

#[test]
fn rust_methods_of_an_outside_trait_reach_the_users_of_the_type() {
    let ws = Workspace::new(RUST);
    // Nothing names `fmt`: `to_string()` and `{}` call it.
    ws.edit("shop/src/cart.rs", "cart of {}", "a cart of {}");
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        [
            "cargo test --lib -- --exact cart::tests::counts cart::tests::totals",
            "cargo test --test api -- --exact shown total_of_a_cart",
            "cargo test --doc",
        ]
    );
}

const RUST_KIT: &[(&str, &str)] = &[
    (
        "kit/Cargo.toml",
        "[package]\nname = \"kit\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    ),
    (
        "kit/src/lib.rs",
        "#[macro_use]\nmod macros;\npub mod alpha;\npub mod beta;\npub mod ports;\npub mod wiring;\n",
    ),
    (
        "kit/src/macros.rs",
        "macro_rules! twice {\n    ($value:expr) => {\n        $value * 2\n    };\n}\n",
    ),
    (
        "kit/src/ports.rs",
        "pub trait Runner {\n    fn run(&self) -> u32;\n}\n",
    ),
    (
        "kit/src/alpha.rs",
        "pub struct Alpha {\n    pub run: u32,\n}\n\nimpl Alpha {\n    pub fn new() -> Self {\n        Alpha { run: 1 }\n    }\n\n    pub fn run(&self) -> u32 {\n        self.run\n    }\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn alpha_runs() {\n        let alpha = Alpha::new();\n        assert_eq!(alpha.run(), 1);\n    }\n}\n",
    ),
    // The trait is declared in one file, implemented in another.
    (
        "kit/src/beta.rs",
        "use crate::ports::Runner;\n\npub struct Beta;\n\nimpl Beta {\n    pub fn new() -> Self {\n        Beta\n    }\n}\n\nimpl Runner for Beta {\n    fn run(&self) -> u32 {\n        twice!(1)\n    }\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn beta_runs() {\n        let beta = Beta::new();\n        assert_eq!(beta.run(), 2);\n    }\n}\n",
    ),
    (
        "kit/src/wiring.rs",
        "use crate::alpha::Alpha;\nuse crate::ports::Runner;\n\npub fn drive(runner: &dyn Runner) -> u32 {\n    runner.run()\n}\n\npub fn read(alpha: &Alpha) -> u32 {\n    alpha.run\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    use crate::beta::Beta;\n\n    #[test]\n    fn drives_beta() {\n        assert_eq!(drive(&Beta::new()), 2);\n    }\n\n    #[test]\n    fn reads_the_field() {\n        assert_eq!(read(&Alpha::new()), 1);\n    }\n}\n",
    ),
];

#[test]
fn rust_method_calls_are_told_apart_by_the_type_of_the_value() {
    let ws = Workspace::new(RUST_KIT);
    // `Alpha::run` and `Runner::run` share a name. `beta.run()` is called
    // on what `Beta::new` returns, `runner.run()` on a `dyn Runner`, and
    // `alpha.run` reads a field: none of them is `Alpha::run`.
    ws.edit(
        "kit/src/alpha.rs",
        "        self.run\n",
        "        self.run + 0\n",
    );
    assert_eq!(
        ws.plan("test").commands("//kit:test"),
        [
            "cargo test --lib -- --exact alpha::tests::alpha_runs",
            "cargo test --doc"
        ]
    );
}

#[test]
fn rust_trait_methods_are_reached_through_the_trait() {
    let ws = Workspace::new(RUST_KIT);
    // `drive` never names `Beta`; it calls `run` on a `dyn Runner`.
    ws.edit("kit/src/beta.rs", "twice!(1)", "twice!(1) + 0");
    assert_eq!(
        ws.plan("test").commands("//kit:test"),
        [
            "cargo test --lib -- --exact beta::tests::beta_runs wiring::tests::drives_beta",
            "cargo test --doc"
        ]
    );
}

// A crate that re-exports another crate's modules whole, so that its own
// code names them as `crate::…`.
const RUST_FACADE: &[(&str, &str)] = &[
    (
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nparts = { path = \"crates/parts\" }\n",
    ),
    (
        "app/src/lib.rs",
        "pub mod engine;\npub mod notes;\npub mod wiring;\npub use parts::*;\n",
    ),
    (
        "app/crates/parts/Cargo.toml",
        "[package]\nname = \"parts\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    ),
    ("app/crates/parts/src/lib.rs", "pub mod ports;\n"),
    (
        "app/crates/parts/src/ports.rs",
        "pub trait Runner {\n    fn run(&self) -> u32;\n}\n\npub trait Label {\n    fn text(&self) -> String;\n}\n",
    ),
    (
        "app/src/engine.rs",
        "use crate::ports::Runner;\n\npub struct Engine;\n\nimpl Runner for Engine {\n    fn run(&self) -> u32 {\n        1\n    }\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn engine_runs() {\n        let engine = Engine;\n        assert_eq!(engine.run(), 1);\n    }\n}\n",
    ),
    (
        "app/src/wiring.rs",
        "use crate::ports::Runner;\n\npub fn drive(runner: &dyn Runner) -> u32 {\n    runner.run()\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    use crate::engine::Engine;\n\n    #[test]\n    fn drives_the_engine() {\n        assert_eq!(drive(&Engine), 1);\n    }\n}\n",
    ),
    // Uses the same re-exported module, and nothing of the engine.
    (
        "app/src/notes.rs",
        "use crate::ports::Label;\n\npub struct Note;\n\nimpl Label for Note {\n    fn text(&self) -> String {\n        String::from(\"note\")\n    }\n}\n\npub fn show(label: &dyn Label) -> String {\n    label.text()\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn shows_a_note() {\n        assert_eq!(show(&Note), \"note\");\n    }\n}\n",
    ),
];

#[test]
fn rust_paths_are_followed_through_a_glob_re_export_of_another_crate() {
    let ws = Workspace::new(RUST_FACADE);
    // `crate::ports` is `parts::ports`, brought in by `pub use parts::*`.
    // `Runner` is therefore a trait of the workspace, reached by the code
    // that calls `run` on one, not by everything that uses the crate.
    ws.edit("app/src/engine.rs", "        1\n", "        1 + 0\n");
    assert_eq!(
        ws.plan("test").commands("//app:test"),
        [
            "cargo test --lib -- --exact engine::tests::engine_runs wiring::tests::drives_the_engine",
            "cargo test --doc"
        ]
    );

    // The same when the module is re-exported by name.
    let named: Vec<(&str, &str)> = RUST_FACADE
        .iter()
        .map(|&(path, source)| match path {
            "app/src/lib.rs" => (
                path,
                "pub mod engine;\npub mod notes;\npub mod wiring;\npub use parts::ports;\n",
            ),
            _ => (path, source),
        })
        .collect();
    let ws = Workspace::new(&named);
    ws.edit("app/src/engine.rs", "        1\n", "        1 + 0\n");
    assert_eq!(
        ws.plan("test").commands("//app:test"),
        [
            "cargo test --lib -- --exact engine::tests::engine_runs wiring::tests::drives_the_engine",
            "cargo test --doc"
        ]
    );
}

#[test]
fn rust_macros_are_found_by_name() {
    let ws = Workspace::new(RUST_KIT);
    // `#[macro_use]` puts `twice!` in scope with no `use` to follow.
    ws.edit("kit/src/macros.rs", "$value * 2", "$value + $value");
    assert_eq!(
        ws.plan("test").commands("//kit:test"),
        [
            "cargo test --lib -- --exact beta::tests::beta_runs wiring::tests::drives_beta",
            "cargo test --doc"
        ]
    );
}

#[test]
fn rust_macro_called_inside_assert_eq_reaches_the_integration_test() {
    let ws = Workspace::new(&[
        (
            "c/Cargo.toml",
            "[package]\nname = \"c\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("c/src/lib.rs", "pub mod mac;\npub mod text;\npub mod wrap;\n"),
        (
            "c/src/mac.rs",
            "#[macro_export]\nmacro_rules! dbl { ($x:expr) => { $x * 2 }; }\npub fn uses_macro() -> i32 { dbl!(2) }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t_mac() { assert_eq!(super::uses_macro(), 4); }\n}\n",
        ),
        ("c/src/text.rs", "pub fn label() -> i32 { 1 }\n"),
        (
            "c/src/wrap.rs",
            "pub fn through_assert() -> i32 {\n    assert_eq!(crate::dbl!(1), 2);\n    1\n}\n\npub fn through_vec() -> Vec<i32> {\n    vec![crate::dbl!(1)]\n}\n\npub fn through_format() -> String {\n    format!(\"{}\", crate::dbl!(1))\n}\n",
        ),
        (
            "c/tests/macro_use.rs",
            "#[test]\nfn integ_macro() { assert_eq!(c::dbl!(3), 6); }\n",
        ),
        (
            "c/tests/text_use.rs",
            "#[test]\nfn integ_text() { assert_eq!(c::text::label(), 1); }\n",
        ),
        (
            "c/tests/wrap_use.rs",
            "#[test]\nfn calls_wrap() {\n    assert_eq!(c::wrap::through_assert(), 1);\n    let _ = c::wrap::through_vec();\n    let _ = c::wrap::through_format();\n}\n",
        ),
    ]);
    ws.edit("c/src/mac.rs", "$x * 2", "$x * 3");
    assert_eq!(
        ws.plan("test").commands("//c:test"),
        [
            "cargo test --lib -- --exact mac::tests::t_mac",
            "cargo test --test macro_use -- --exact integ_macro",
            "cargo test --test wrap_use -- --exact calls_wrap",
            "cargo test --doc",
        ]
    );
}

#[test]
fn rust_manifest_change_runs_in_full() {
    let ws = Workspace::new(RUST);
    ws.edit("shop/Cargo.toml", "0.1.0", "0.2.0");
    let plan = ws.plan("test");
    assert!(plan.commands("//shop:test").is_empty());
    assert!(plan
        .notes("//shop:test")
        .contains("shop/Cargo.toml changed; running in full"));
}

/// Issue repro: editing the library root must run the original `cargo test`,
/// not a narrowed plan that skips tests the edit made uncompilable.
///
/// Comment-only edits do not short-circuit before triggers. Inert lines are
/// skipped only while seeding, and a library root is classified as a trigger
/// before that. A comment-only library-root edit therefore runs the original
/// command, matching the README.
#[test]
fn rust_library_root_change_runs_the_original_command() {
    let ws = Workspace::new(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"c\", \"app\"]\nresolver = \"2\"\n",
        ),
        (
            "c/Cargo.toml",
            "[package]\nname = \"c\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "c/src/lib.rs",
            "// crate root\npub mod mac;\npub mod text;\n",
        ),
        ("c/src/mac.rs", "pub fn from_macro() -> u32 {\n    1\n}\n"),
        ("c/src/text.rs", "pub fn from_text() -> u32 {\n    2\n}\n"),
        (
            "c/tests/macro_use.rs",
            "use c::mac;\n\n#[test]\nfn integ_macro() {\n    assert_eq!(mac::from_macro(), 1);\n}\n",
        ),
        (
            "c/tests/text_use.rs",
            "use c::text;\n\n#[test]\nfn integ_text() {\n    assert_eq!(text::from_text(), 2);\n}\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nc = { path = \"../c\" }\n",
        ),
        (
            "app/src/lib.rs",
            "pub fn uses_c() -> u32 {\n    c::text::from_text()\n}\n",
        ),
        (
            "app/tests/uses.rs",
            "#[test]\nfn uses_the_crate() {\n    assert_eq!(app::uses_c(), 2);\n}\n",
        ),
    ]);

    ws.edit("c/src/lib.rs", "pub mod text;", "mod text;");
    let plan = ws.plan("test");
    assert!(
        plan.commands("//c:test").is_empty(),
        "library root was narrowed: {plan:#?}"
    );
    let notes = plan.notes("//c:test");
    assert!(
        notes.contains("src/lib.rs is the library root; running in full"),
        "{notes}"
    );
    assert!(
        plan.commands("//app:test").is_empty(),
        "dependent was narrowed: {plan:#?}"
    );
    let app_notes = plan.notes("//app:test");
    assert!(
        app_notes.contains("running in full"),
        "dependent was not planned in full: {app_notes}"
    );

    // A sibling module is not the library root.
    ws.git(&["checkout", "-q", "."]);
    ws.edit("c/src/mac.rs", "1", "3");
    let plan = ws.plan("test");
    let commands = plan.commands("//c:test");
    assert!(
        commands.iter().any(|command| command.contains("macro_use"))
            && commands.iter().all(|command| !command.contains("text_use")),
        "mac.rs was not narrowed: {plan:#?}"
    );
    assert!(
        !plan.notes("//c:test").contains("is the library root"),
        "{plan:#?}"
    );

    // Comment-only: still the library root, so the original command runs.
    ws.git(&["checkout", "-q", "."]);
    ws.edit("c/src/lib.rs", "// crate root", "// library root");
    let plan = ws.plan("test");
    assert!(
        plan.commands("//c:test").is_empty(),
        "comment-only library root was narrowed: {plan:#?}"
    );
    assert!(
        plan.notes("//c:test")
            .contains("src/lib.rs is the library root; running in full"),
        "{}",
        plan.notes("//c:test")
    );

    // `[lib] path` names the root, not the conventional src/lib.rs.
    let custom = Workspace::new(&[
        (
            "rooted/Cargo.toml",
            "[package]\nname = \"rooted\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"shared/lib.rs\"\n",
        ),
        ("rooted/shared/lib.rs", "pub fn value() -> u32 {\n    1\n}\n"),
        (
            "rooted/tests/uses.rs",
            "#[test]\nfn uses_it() {\n    assert_eq!(rooted::value(), 1);\n}\n",
        ),
    ]);
    custom.edit("rooted/shared/lib.rs", "1", "2");
    let plan = custom.plan("test");
    assert!(
        plan.commands("//rooted:test").is_empty(),
        "custom library root was narrowed: {plan:#?}"
    );
    assert!(
        plan.notes("//rooted:test")
            .contains("shared/lib.rs is the library root; running in full"),
        "{}",
        plan.notes("//rooted:test")
    );

    // The root can sit outside the package. The crate that compiles it runs
    // in full even though no project directory contains the file.
    let external = Workspace::new(&[
        (
            "member/Cargo.toml",
            "[package]\nname = \"member\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"../shared/lib.rs\"\n",
        ),
        ("shared/lib.rs", "pub fn value() -> u32 {\n    1\n}\n"),
        (
            "member/tests/uses.rs",
            "#[test]\nfn uses_it() {\n    assert_eq!(member::value(), 1);\n}\n",
        ),
    ]);
    external.edit("shared/lib.rs", "1", "2");
    let plan = external.plan("test");
    assert!(
        plan.commands("//member:test").is_empty(),
        "external library root was narrowed: {plan:#?}"
    );
    assert!(
        plan.notes("//member:test")
            .contains("shared/lib.rs is the library root; running in full"),
        "{}",
        plan.notes("//member:test")
    );

    // `workspace = true` is not a path edge. Seeding still selects the tests
    // that name the changed library-root function; the library itself runs
    // in full.
    let named = Workspace::new(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"lib\", \"user\"]\nresolver = \"2\"\n\n[workspace.dependencies]\nlib = { path = \"lib\" }\n",
        ),
        (
            "lib/Cargo.toml",
            "[package]\nname = \"lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("lib/src/lib.rs", "pub fn value() -> u32 {\n    1\n}\n"),
        (
            "user/Cargo.toml",
            "[package]\nname = \"user\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nlib = { workspace = true }\n",
        ),
        (
            "user/src/lib.rs",
            "pub fn read() -> u32 {\n    lib::value()\n}\n",
        ),
        (
            "user/tests/reads.rs",
            "#[test]\nfn reads() {\n    assert_eq!(user::read(), 1);\n}\n",
        ),
    ]);
    named.edit("lib/src/lib.rs", "1", "2");
    let plan = named.plan("test");
    assert!(
        plan.commands("//lib:test").is_empty(),
        "library root was narrowed: {plan:#?}"
    );
    assert!(
        plan.notes("//lib:test")
            .contains("lib/src/lib.rs is the library root; running in full"),
        "{}",
        plan.notes("//lib:test")
    );
    let user = plan.commands("//user:test");
    assert!(
        user.iter().any(|command| command.contains("reads"))
            && user
                .iter()
                .all(|command| !command.contains("running in full")),
        "source-only dependent was not selected: {plan:#?}"
    );
}

#[test]
fn python_change_selects_test_files_through_imports() {
    let ws = Workspace::new(&[
        (
            "py/pyproject.toml",
            "[project]\nname = \"shop\"\nversion = \"0.1.0\"\n[tool.pytest.ini_options]\n",
        ),
        ("py/shop/__init__.py", ""),
        (
            "py/shop/money.py",
            "def add(a, b):\n    return a + b\n\n\ndef fmt(n):\n    return f\"${n}\"\n",
        ),
        (
            "py/tests/conftest.py",
            "import pytest\n\n\n@pytest.fixture\ndef wallet():\n    return 1\n",
        ),
        (
            "py/tests/test_add.py",
            "from shop.money import add\n\n\ndef test_add():\n    assert add(1, 2) == 3\n",
        ),
        (
            "py/tests/test_fmt.py",
            "from shop import money\n\n\ndef test_fmt(wallet):\n    assert money.fmt(wallet) == \"$1\"\n",
        ),
    ]);
    ws.edit("py/shop/money.py", "return a + b", "return b + a");
    assert_eq!(
        ws.plan("test").commands("//py:test"),
        ["pytest tests/test_add.py"]
    );

    // A fixture is used by parameter name, with no import of conftest.py.
    ws.git(&["checkout", "-q", "."]);
    ws.edit("py/tests/conftest.py", "return 1", "return 2");
    assert_eq!(
        ws.plan("test").commands("//py:test"),
        ["pytest tests/test_fmt.py"]
    );
}

/// Files named by a narrowed pytest command, in path order.
fn pytest_files(plan: &Plan) -> Vec<String> {
    let address = plan
        .runs()
        .into_iter()
        .find(|address| address.ends_with(":test"))
        .unwrap_or_else(|| panic!("no test target in {plan:#?}"));
    let commands = plan.commands(address);
    assert_eq!(commands.len(), 1, "{plan:#?}");
    let mut files: Vec<String> = commands[0]
        .split_whitespace()
        .skip_while(|arg| *arg != "pytest")
        .skip(1)
        .map(str::to_string)
        .collect();
    files.sort();
    files
}

#[test]
fn python_submodule_import_runs_the_package_init() {
    // Issue 242. A root project must ignore `.aster`: the first plan writes
    // `.aster/cache`, and an unignored cache file makes the next plan run in full.
    let ws = Workspace::new(&[
        (
            ".gitignore",
            ".aster\nnode_modules\ntarget\n__pycache__\n.pytest_cache\n",
        ),
        (
            "pyproject.toml",
            "[project]\nname = \"pkg\"\nversion = \"0.1\"\n[tool.pytest.ini_options]\ntestpaths = [\"tests\"]\npythonpath = [\".\"]\n",
        ),
        ("pkg/__init__.py", "X = 1\n"),
        ("pkg/core.py", "def add(a, b):\n    return a + b\n"),
        (
            "tests/test_x.py",
            "import pkg\n\ndef test_x():\n    assert pkg.X == 1\n",
        ),
        (
            "tests/test_core.py",
            "from pkg.core import add\n\ndef test_add():\n    assert add(1, 2) == 3\n",
        ),
    ]);
    ws.edit(
        "pkg/__init__.py",
        "X = 1\n",
        "X = 1\nraise RuntimeError(\"boom at import\")\n",
    );
    assert_eq!(
        pytest_files(&ws.plan("test")),
        ["tests/test_core.py", "tests/test_x.py"]
    );

    // A core-only edit must not select the test that imports the package alone.
    ws.git(&["checkout", "-q", "."]);
    ws.edit("pkg/core.py", "return a + b", "return b + a");
    assert_eq!(pytest_files(&ws.plan("test")), ["tests/test_core.py"]);

    // `from .core import add` in a sibling, and `import pkg.core as c`, also
    // run the package `__init__.py`. `pkg/test_rel.py` reaches that init only
    // through the relative spec.
    let ws = Workspace::new(&[
        (
            ".gitignore",
            ".aster\nnode_modules\ntarget\n__pycache__\n.pytest_cache\n",
        ),
        (
            "pyproject.toml",
            "[project]\nname = \"pkg\"\nversion = \"0.1\"\n[tool.pytest.ini_options]\ntestpaths = [\"tests\"]\npythonpath = [\".\"]\n",
        ),
        ("pkg/__init__.py", "X = 1\n"),
        ("pkg/core.py", "def add(a, b):\n    return a + b\n"),
        (
            "pkg/sibling.py",
            "from .core import add\n\ndef use(n):\n    return add(n, 1)\n",
        ),
        (
            "pkg/test_rel.py",
            "from .core import add\n\ndef test_rel():\n    assert add(1, 2) == 3\n",
        ),
        (
            "tests/test_alias.py",
            "import pkg.core as c\n\ndef test_alias():\n    assert c.add(1, 2) == 3\n",
        ),
        (
            "tests/test_x.py",
            "import pkg\n\ndef test_x():\n    assert pkg.X == 1\n",
        ),
        (
            "tests/test_sibling.py",
            "from pkg.sibling import use\n\ndef test_sibling():\n    assert use(1) == 2\n",
        ),
    ]);
    ws.edit(
        "pkg/__init__.py",
        "X = 1\n",
        "X = 1\nraise RuntimeError(\"boom at import\")\n",
    );
    assert_eq!(
        pytest_files(&ws.plan("test")),
        [
            "pkg/test_rel.py",
            "tests/test_alias.py",
            "tests/test_sibling.py",
            "tests/test_x.py",
        ]
    );
    ws.git(&["checkout", "-q", "."]);
    ws.edit("pkg/core.py", "return a + b", "return b + a");
    assert_eq!(
        pytest_files(&ws.plan("test")),
        [
            "pkg/test_rel.py",
            "tests/test_alias.py",
            "tests/test_sibling.py",
        ]
    );
}

#[test]
fn python_renamed_import_in_init_reaches_alias_users() {
    // Issue 243: `from .core import sub as minus` must carry a change to
    // `sub` through to `from pkg import minus`, even when another test
    // names `sub` directly. `test_add.py` is the named user of the
    // unaliased re-export, so editing `add` must not fall back to every
    // user of the module.
    let ws = Workspace::new(&[
        (
            ".gitignore",
            ".aster\nnode_modules\ntarget\n__pycache__\n.pytest_cache\n",
        ),
        (
            "pyproject.toml",
            "[project]\nname = \"pkg\"\nversion = \"0.1\"\n[tool.pytest.ini_options]\ntestpaths = [\"tests\"]\npythonpath = [\".\"]\n",
        ),
        (
            "pkg/__init__.py",
            "from .core import sub as minus\nfrom .core import add\n",
        ),
        (
            "pkg/core.py",
            "def add(a, b):\n    return a + b\n\n\ndef sub(a, b):\n    return a - b\n",
        ),
        (
            "tests/test_minus.py",
            "from pkg import minus\n\n\ndef test_minus():\n    assert minus(3, 1) == 2\n",
        ),
        (
            "tests/test_sub.py",
            "from pkg.core import sub\n\n\ndef test_sub():\n    assert sub(3, 1) == 2\n",
        ),
        (
            "tests/test_add.py",
            "from pkg import add\n\n\ndef test_add():\n    assert add(1, 2) == 3\n",
        ),
    ]);
    ws.edit("pkg/core.py", "return a - b", "return a - b + 1");
    assert_eq!(
        ws.plan("test").commands("//:test"),
        ["pytest tests/test_minus.py tests/test_sub.py"]
    );

    ws.git(&["checkout", "-q", "."]);
    ws.edit("pkg/core.py", "return a + b", "return b + a");
    assert_eq!(
        ws.plan("test").commands("//:test"),
        ["pytest tests/test_add.py"]
    );

    // Changing the alias import itself still seeds the alias definition.
    ws.git(&["checkout", "-q", "."]);
    ws.edit(
        "pkg/__init__.py",
        "from .core import sub as minus",
        "from .core import sub as minus  # keep",
    );
    assert_eq!(
        ws.plan("test").commands("//:test"),
        ["pytest tests/test_minus.py"]
    );
}

#[test]
fn wrapper_targets_narrow_their_test_prerequisite() {
    let mut files = ELIXIR.to_vec();
    files.push((
        "shop/aster.toml",
        "[targets.test-ci]\ncommand = \"true\"\ndepends_on = [\"//self:test\"]\n\n[targets.check]\ncommand = \"bash -c 'mix test && mix credo'\"\n",
    ));
    let ws = Workspace::new(&files);
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");

    let output = ws.aster(&[
        "affected",
        "test-ci",
        "--base=HEAD",
        "--related",
        "--dry-run",
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("command: mix test test/shop/tax_test.exs"),
        "{stdout}"
    );

    // A command Aster cannot read as a test runner is left as written.
    let plan = ws.plan("check");
    assert!(plan.commands("//shop:check").is_empty());
    assert!(plan
        .notes("//shop:check")
        .contains("not a test command Aster can narrow"));
}

#[cfg(unix)]
#[test]
fn related_run_passes_selected_tests_to_a_files_placeholder() {
    use std::os::unix::fs::PermissionsExt;

    let mut files = ELIXIR.to_vec();
    files.push((
        "shop/aster.toml",
        "[targets.deps]\ncommand = \"true\"\n\n[targets.test]\ncommand = \"./record.sh {files}\"\ncapabilities = [\"files_list\"]\n",
    ));
    files.push((
        "shop/record.sh",
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > ran.txt\n",
    ));
    let ws = Workspace::new(&files);
    let script = ws.root().join("shop/record.sh");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    ws.git(&["commit", "-qam", "executable"]);
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );

    let output = ws.aster(&["affected", "test", "--base=HEAD", "--related", "--no-cache"]);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let ran = fs::read_to_string(ws.root().join("shop/ran.txt")).unwrap();
    assert_eq!(ran.trim(), "test/shop/cart_test.exs");
}

/// The Elixir fixture plus two shard projects that each run half of its
/// tests from their own directory, and a wrapper that runs a named test
/// target of it.
fn sharded() -> Vec<(&'static str, &'static str)> {
    let mut files = ELIXIR.to_vec();
    files.push((
        "shop/aster.toml",
        "[targets.smoke]\ncommand = \"mix test test/shop/cart_test.exs test/shop/tax_test.exs\"\n",
    ));
    files.push((
        "shop-shard-1/package.json",
        r#"{"name":"shop-shard-1","private":true}"#,
    ));
    files.push((
        "shop-shard-1/aster.toml",
        "depends_on = [\"//shop\"]\n\n[targets.test-ci]\ncommand = \"bash -c 'cd ../shop && MIX_TEST_PARTITION=1 exec mix test --warnings-as-errors --partitions 2'\"\ndepends_on = [\"//shop:deps\"]\n",
    ));
    files.push((
        "shop-shard-2/package.json",
        r#"{"name":"shop-shard-2","private":true}"#,
    ));
    files.push((
        "shop-shard-2/aster.toml",
        "depends_on = [\"//shop\"]\n\n[targets.test-ci]\ncommand = \"bash -c 'cd ../shop && MIX_TEST_PARTITION=2 exec mix test --warnings-as-errors --partitions 2'\"\ndepends_on = [\"//shop:deps\"]\n",
    ));
    files.push((
        "shop-smoke/package.json",
        r#"{"name":"shop-smoke","private":true}"#,
    ));
    files.push((
        "shop-smoke/aster.toml",
        "depends_on = [\"//shop\"]\n\n[targets.test-ci]\ncommand = \"true\"\ndepends_on = [\"//shop:smoke\"]\n",
    ));
    files
}

#[test]
fn shard_projects_run_their_slice_of_the_selected_tests() {
    // Packing off: each shard deals out the selection as Mix does.
    let ws = Workspace::with_config("[affected.related]\npack_shards_up_to = 0\n", &sharded());
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );
    // Both pricing functions changed, so two test files are selected. Mix
    // deals them out, one to each partition.
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");
    let plan = ws.plan("test-ci");
    for shard in ["1", "2"] {
        let commands = plan.commands(&format!("//shop-shard-{shard}:test-ci"));
        assert_eq!(commands.len(), 1, "{plan:#?}");
        assert_eq!(
            shell_words::split(&commands[0]).unwrap(),
            [
                "bash".to_string(),
                "-c".to_string(),
                format!(
                    "cd ../shop && MIX_TEST_PARTITION={shard} exec mix test --warnings-as-errors \
                     --partitions 2 test/shop/cart_test.exs test/shop/tax_test.exs"
                ),
            ]
        );
    }
    let notes = plan.notes("//shop-shard-1:test-ci");
    assert!(
        notes.contains("sum (shop/lib/shop/pricing.ex:3)"),
        "{notes}"
    );
}

#[test]
fn a_shard_whose_partition_gets_no_selected_file_is_skipped() {
    // Packing off, so only the partition rule decides.
    let ws = Workspace::with_config("[affected.related]\npack_shards_up_to = 0\n", &sharded());
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );
    // One file is selected. `mix test --partitions 2` gives it to the first
    // partition; the second would fail, saying its paths match nothing.
    let plan = ws.plan("test-ci");
    assert_eq!(
        plan.commands("//shop-shard-1:test-ci"),
        ["bash -c 'cd ../shop && MIX_TEST_PARTITION=1 exec mix test --warnings-as-errors --partitions 2 test/shop/cart_test.exs'"]
    );
    assert!(
        !plan.runs().iter().any(|addr| addr.contains("shop-shard-2")),
        "{plan:#?}"
    );
}

#[test]
fn a_small_selection_runs_whole_in_the_first_shard_and_the_other_shards_start_no_lane() {
    let ws = Workspace::new(&sharded());
    // Setup: both pricing functions changed, so two test files are
    // selected. With the default threshold that is far too little work to
    // repay a cold boot on a second lane.
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");

    // Plan: shard 1 lists every selected file and no `--partitions`, so
    // Mix cannot deal any of them away; it keeps MIX_TEST_PARTITION=1, which
    // names the shard's databases.
    let plan = ws.plan("test-ci");
    let commands = plan.commands("//shop-shard-1:test-ci");
    assert_eq!(commands.len(), 1, "{plan:#?}");
    assert_eq!(
        shell_words::split(&commands[0]).unwrap(),
        [
            "bash".to_string(),
            "-c".to_string(),
            "cd ../shop && MIX_TEST_PARTITION=1 exec mix test --warnings-as-errors \
             test/shop/cart_test.exs test/shop/tax_test.exs"
                .to_string(),
        ]
    );

    // Outcome: shard 2 is not in the matrix, and the plan says why.
    assert!(
        !plan.runs().iter().any(|addr| addr.contains("shop-shard-2")),
        "{plan:#?}"
    );
    assert!(plan.skipped.contains(&"//shop-shard-2:test-ci".to_string()));
}

#[test]
fn a_selection_that_needs_every_shard_still_fans_out_to_every_shard() {
    // Setup: the threshold is one file, and two are selected.
    let ws = Workspace::with_config("[affected.related]\npack_shards_up_to = 1\n", &sharded());
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");

    // Plan: both shards run, each with its `--partitions 2` slice.
    let plan = ws.plan("test-ci");
    for shard in ["1", "2"] {
        let commands = plan.commands(&format!("//shop-shard-{shard}:test-ci"));
        assert_eq!(commands.len(), 1, "{plan:#?}");
        assert!(
            commands[0].contains(&format!("MIX_TEST_PARTITION={shard}"))
                && commands[0].contains("--partitions 2"),
            "{commands:?}"
        );
    }

    // A selection exactly at the threshold packs.
    let ws = Workspace::with_config("[affected.related]\npack_shards_up_to = 2\n", &sharded());
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");
    let plan = ws.plan("test-ci");
    assert!(
        !plan.runs().iter().any(|addr| addr.contains("shop-shard-2")),
        "{plan:#?}"
    );
}

/// The sharded fixture with three shards instead of two.
fn three_shards() -> Vec<(&'static str, String)> {
    let mut files: Vec<(&'static str, String)> = sharded()
        .into_iter()
        .map(|(path, body)| (path, body.replace("--partitions 2", "--partitions 3")))
        .collect();
    files.push((
        "shop-shard-3/package.json",
        r#"{"name":"shop-shard-3","private":true}"#.to_string(),
    ));
    files.push((
        "shop-shard-3/aster.toml",
        "depends_on = [\"//shop\"]\n\n[targets.test-ci]\ncommand = \"bash -c 'cd ../shop && MIX_TEST_PARTITION=3 exec mix test --warnings-as-errors --partitions 3'\"\ndepends_on = [\"//shop:deps\"]\n".to_string(),
    ));
    files
}

#[test]
fn a_selection_runs_in_as_few_shards_as_the_threshold_allows() {
    // Setup: three shards, a threshold of one file, and two files selected.
    let files = three_shards();
    let files: Vec<(&str, &str)> = files.iter().map(|(p, b)| (*p, b.as_str())).collect();
    let ws = Workspace::with_config("[affected.related]\npack_shards_up_to = 1\n", &files);
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");

    // Plan: two files need two shards. Shards 1 and 2 deal them out as two
    // partitions; shard 3 does not start a cold boot for nothing.
    let plan = ws.plan("test-ci");
    for shard in ["1", "2"] {
        let commands = plan.commands(&format!("//shop-shard-{shard}:test-ci"));
        assert_eq!(commands.len(), 1, "{plan:#?}");
        assert_eq!(
            shell_words::split(&commands[0]).unwrap()[2],
            format!(
                "cd ../shop && MIX_TEST_PARTITION={shard} exec mix test --warnings-as-errors \
                 test/shop/cart_test.exs test/shop/tax_test.exs --partitions 2"
            )
        );
    }
    assert!(
        plan.skipped.contains(&"//shop-shard-3:test-ci".to_string()),
        "{plan:#?}"
    );
}

#[test]
fn an_all_run_keeps_every_shard_on_its_own_partition() {
    let ws = Workspace::new(&sharded());
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );

    // `--all` selects every project and does not narrow, so the packing
    // threshold has nothing to act on: both shards run their command as
    // written (no replacement command).
    let output = ws.aster(&["--json", "affected", "test-ci", "--all", "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    let targets: Vec<&Value> = json["targets"].as_array().unwrap().iter().collect();
    for shard in ["1", "2"] {
        let address = format!("//shop-shard-{shard}:test-ci");
        let entry = targets
            .iter()
            .find(|t| t["address"] == address.as_str())
            .unwrap_or_else(|| panic!("{address} missing: {json:#}"));
        assert!(
            entry["commands"].as_array().is_none_or(|c| c.is_empty()),
            "{entry:#}"
        );
    }
}

#[test]
fn a_manifest_change_runs_every_shard_in_full_whatever_the_threshold() {
    // A change that runs the whole project is not a small selection.
    let ws = Workspace::new(&sharded());
    ws.edit("shop/mix.exs", "0.1.0", "0.2.0");
    let plan = ws.plan("test-ci");
    for shard in ["1", "2"] {
        assert!(
            plan.notes(&format!("//shop-shard-{shard}:test-ci"))
                .contains("running as written"),
            "{plan:#?}"
        );
    }
}

#[test]
fn shard_projects_are_skipped_when_no_test_reaches_the_change() {
    let ws = Workspace::new(&sharded());
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "# Sums the items.",
        "# Adds them up.",
    );
    let plan = ws.plan("test-ci");
    assert!(
        !plan
            .runs()
            .iter()
            .any(|addr| addr.contains("shard") || addr.contains("smoke")),
        "{plan:#?}"
    );
    // Nothing the shards run is affected, so they are not selected at all.
    assert!(
        plan.targets.keys().all(|addr| addr == "//shop:test-ci"),
        "{plan:#?}"
    );
}

#[test]
fn shard_projects_run_in_full_when_the_sharded_project_does() {
    let ws = Workspace::new(&sharded());
    ws.edit("shop/mix.exs", "0.1.0", "0.2.0");
    let plan = ws.plan("test-ci");
    assert!(plan.commands("//shop-shard-1:test-ci").is_empty());
    assert!(plan
        .notes("//shop-shard-1:test-ci")
        .contains("shop/mix.exs changed; running as written"));
}

#[test]
fn shard_projects_run_as_written_when_their_own_target_changes() {
    let ws = Workspace::new(&sharded());
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );
    ws.edit(
        "shop-shard-1/aster.toml",
        "--partitions 2",
        "--partitions 2 --trace",
    );
    let plan = ws.plan("test-ci");
    assert!(plan.commands("//shop-shard-1:test-ci").is_empty());
    assert!(plan
        .notes("//shop-shard-1:test-ci")
        .contains("shop-shard-1/aster.toml changed target test-ci; running as written"));
    // The other shard still narrows: to nothing, as the one selected file
    // is not in its partition.
    assert!(
        !plan.runs().iter().any(|addr| addr.contains("shop-shard-2")),
        "{plan:#?}"
    );
}

#[test]
fn wrapper_projects_narrow_the_test_target_they_depend_on() {
    let ws = Workspace::new(&sharded());
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");
    let output = ws.aster(&[
        "affected",
        "test-ci",
        "--base=HEAD",
        "--related",
        "--dry-run",
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    // The named target lists two files; only the one that reaches the
    // change is kept.
    assert!(
        stdout.contains("command: mix test test/shop/tax_test.exs"),
        "{stdout}"
    );
    assert!(stdout.contains("//shop-smoke:test-ci"), "{stdout}");
}

#[test]
fn test_only_changes_do_not_run_dependents_in_other_languages() {
    let mut files = sharded();
    files.push((
        "portal/package.json",
        r#"{"name":"portal","scripts":{"test":"vitest run"}}"#,
    ));
    files.push(("portal/aster.toml", "depends_on = [\"//shop\"]\n"));
    files.push(("portal/src/a.test.ts", "it(\"runs\", () => {});\n"));
    let ws = Workspace::new(&files);
    // Only a test of the Elixir project changes: what it provides to the
    // JavaScript project that depends on it is the same.
    ws.edit("shop/test/shop/tax_test.exs", "== 2.0", "== 2.00");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/shop/tax_test.exs"]
    );
    assert!(!plan.runs().contains(&"//portal:test"), "{plan:#?}");

    // A change to its code does reach the dependent, which runs in full.
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");
    let plan = ws.plan("test");
    assert!(plan
        .notes("//portal:test")
        .contains("depends on //shop, which is in another language"));
}

/// The Elixir fixture plus a project marked as JavaScript whose one test is
/// an Elixir test of the shop's code, run from the shop's directory.
fn outside_test() -> Vec<(&'static str, &'static str)> {
    let mut files = ELIXIR.to_vec();
    files.push((
        "shop-proof/package.json",
        r#"{"name":"shop-proof","private":true}"#,
    ));
    files.push((
        "shop-proof/aster.toml",
        "depends_on = [\"//shop\"]\n\n[targets.test-ci]\ncommand = \"bash -c 'cd ../shop && exec mix test ../shop-proof/proof_test.exs'\"\n",
    ));
    files.push(("shop-proof/proof_test.exs", PROOF));
    files
}

const PROOF: &str = "defmodule ShopProof.ProofTest do\n  use ExUnit.Case\n\n  test \"tax\" do\n    assert Shop.Pricing.tax(10) == 2.0\n  end\nend\n";

#[test]
fn a_test_in_another_project_follows_the_code_it_names() {
    let ws = Workspace::new(&outside_test());
    // The proof never reaches `sum`: the dependency changed, and the
    // project that depends on it has nothing to run.
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );
    let plan = ws.plan("test-ci");
    assert!(!plan.runs().contains(&"//shop-proof:test-ci"), "{plan:#?}");

    // It does reach `tax`, and its command names a file outside the
    // project it runs in, so it runs as written.
    ws.git(&["checkout", "-q", "--", "."]);
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");
    let plan = ws.plan("test-ci");
    assert!(
        plan.commands("//shop-proof:test-ci").is_empty(),
        "{plan:#?}"
    );
    let notes = plan.notes("//shop-proof:test-ci");
    assert!(
        notes.contains("proof_test.exs: tax (shop/lib/shop/pricing.ex:5)"),
        "{notes}"
    );
    assert!(notes.contains("running as written"), "{notes}");
}

#[test]
fn a_dependent_that_may_use_the_dependency_another_way_runs_in_full() {
    let full = |files: &[(&str, &str)]| {
        let ws = Workspace::new(files);
        ws.edit(
            "shop/lib/shop/pricing.ex",
            "Enum.sum(items)",
            "Enum.sum(items) + 0",
        );
        let plan = ws.plan("test-ci");
        assert!(
            plan.notes("//shop-proof:test-ci")
                .contains("depends on //shop, which is in another language"),
            "{plan:#?}"
        );
    };
    // No code in the dependency's language at all.
    let mut files = outside_test();
    files.retain(|(path, _)| *path != "shop-proof/proof_test.exs");
    full(&files);
    // A test in a second language, which the Elixir graph says nothing
    // about.
    let mut files = outside_test();
    files.push(("shop-proof/src/a.test.ts", "it(\"runs\", () => {});\n"));
    full(&files);
    // A path into the dependency: something there is read or launched.
    let mut files = outside_test();
    files.push((
        "shop-proof/launch_test.exs",
        "defmodule ShopProof.LaunchTest do\n  use ExUnit.Case\n\n  test \"boots\" do\n    assert File.dir?(\"../shop/priv\")\n  end\nend\n",
    ));
    full(&files);
}

#[test]
fn a_selected_test_in_another_language_keeps_the_project_running() {
    let mut files = ELIXIR.to_vec();
    files.push((
        "portal/package.json",
        r#"{"name":"portal","scripts":{"test":"vitest run"}}"#,
    ));
    files.push(("portal/src/a.ts", "export const a = () => 1;\n"));
    files.push((
        "portal/src/a.test.ts",
        "import { a } from \"./a\";\nit(\"runs\", () => { a(); });\n",
    ));
    files.push(("portal/src/b.test.ts", "it(\"idles\", () => {});\n"));
    files.push(("portal/proof_test.exs", PROOF));
    let ws = Workspace::new(&files);
    ws.edit("portal/src/a.ts", "=> 1", "=> 2");
    let plan = ws.plan("test");
    assert_eq!(plan.commands("//portal:test").len(), 1, "{plan:#?}");

    // The change now also reaches the Elixir test, which `vitest` cannot
    // be narrowed to: nothing is narrowed on the strength of the rest.
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");
    let plan = ws.plan("test");
    assert!(plan.commands("//portal:test").is_empty(), "{plan:#?}");
    assert!(
        plan.notes("//portal:test")
            .contains("a selected test is not in the project's own language"),
        "{plan:#?}"
    );
}

/// A Go gateway and an Elixir platform that depends on it without importing
/// it: only some of the platform's tests launch or read the gateway. Two
/// shard projects run the platform's suite, and a JavaScript portal depends
/// on the platform.
fn gateway_workspace(platform_toml: &str, portal_toml: &str) -> Vec<(String, String)> {
    let mut files: Vec<(&str, String)> = vec![
        ("gateway/go.mod", "module example.com/gateway\n\ngo 1.22\n".into()),
        (
            "gateway/main.go",
            "package main\n\nfunc Serve() int { return 1 }\n\nfunc main() { Serve() }\n".into(),
        ),
        ("gateway/configs/a.yaml", "name: a\n".into()),
        (
            "platform/mix.exs",
            "defmodule Platform.MixProject do\n  use Mix.Project\n  def project, do: [app: :platform, version: \"0.1.0\"]\nend\n".into(),
        ),
        ("platform/aster.toml", platform_toml.into()),
        (
            "platform/lib/platform/assets.ex",
            "defmodule Platform.Assets do\n  @dir Path.expand(\"../../../gateway/configs\", __DIR__)\n\n  def dir, do: @dir\nend\n".into(),
        ),
        (
            "platform/test/support/gateway.ex",
            "defmodule Platform.TestSupport.Gateway do\n  @root Path.expand(\"../../../gateway\", __DIR__)\n\n  def root, do: @root\nend\n".into(),
        ),
        (
            "platform/test/gateway_test.exs",
            "defmodule Platform.GatewayTest do\n  use ExUnit.Case\n  alias Platform.TestSupport.Gateway\n\n  test \"builds\" do\n    assert Gateway.root()\n  end\nend\n".into(),
        ),
        (
            "platform/test/direct_test.exs",
            "defmodule Platform.DirectTest do\n  use ExUnit.Case\n\n  test \"reads\" do\n    assert File.read!(\"gateway/configs/a.yaml\")\n  end\nend\n".into(),
        ),
        (
            "platform/test/assets_test.exs",
            "defmodule Platform.AssetsTest do\n  use ExUnit.Case\n\n  test \"dir\" do\n    assert Platform.Assets.dir()\n  end\nend\n".into(),
        ),
        (
            "platform/test/pure_test.exs",
            "defmodule Platform.PureTest do\n  use ExUnit.Case\n\n  test \"pure\" do\n    assert 1 + 1 == 2\n  end\nend\n".into(),
        ),
        ("platform-shard-1/package.json", r#"{"name":"platform-shard-1","private":true}"#.into()),
        (
            "platform-shard-1/aster.toml",
            "depends_on = [\"//platform\"]\n\n[targets.test-ci]\ncommand = \"bash -c 'cd ../platform && MIX_TEST_PARTITION=1 exec mix test --partitions 2'\"\n".into(),
        ),
        ("platform-shard-2/package.json", r#"{"name":"platform-shard-2","private":true}"#.into()),
        (
            "platform-shard-2/aster.toml",
            "depends_on = [\"//platform\"]\n\n[targets.test-ci]\ncommand = \"bash -c 'cd ../platform && MIX_TEST_PARTITION=2 exec mix test --partitions 2'\"\n".into(),
        ),
        (
            "portal/package.json",
            r#"{"name":"portal","scripts":{"test":"vitest run","test-ci":"vitest run"}}"#.into(),
        ),
        ("portal/aster.toml", portal_toml.into()),
        (
            "portal/src/schema.test.ts",
            "import { readFileSync } from \"fs\";\n\nit(\"reads\", () => {\n  readFileSync(\"../../platform/lib/platform/assets.ex\");\n});\n".into(),
        ),
        ("portal/src/pure.test.ts", "it(\"adds\", () => {\n  expect(1 + 1).toBe(2);\n});\n".into()),
    ];
    files.sort();
    files.into_iter().map(|(p, c)| (p.to_string(), c)).collect()
}

fn gateway(platform_toml: &str, portal_toml: &str) -> Workspace {
    let files = gateway_workspace(platform_toml, portal_toml);
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    Workspace::new(&files)
}

const GATEWAY_INFER: &str =
    "depends_on = [\"//gateway\"]\n\n[consumes.\"//gateway\"]\ninfer = true\n";
const PORTAL_INFER: &str =
    "depends_on = [\"//platform\"]\n\n[consumes.\"//platform\"]\ninfer = true\n";

fn change_gateway(ws: &Workspace) {
    ws.edit("gateway/main.go", "return 1", "return 2");
}

fn change_gateway_config(ws: &Workspace) {
    ws.edit("gateway/configs/a.yaml", "name: a", "name: b");
}

#[test]
fn cross_language_dependent_runs_only_the_tests_that_consume_the_dependency() {
    let ws = gateway(GATEWAY_INFER, "depends_on = [\"//platform\"]\n");
    change_gateway_config(&ws);
    let plan = ws.plan("test");
    // The helper that names the gateway's directory reaches the test that
    // uses it, as does the library module that names its configs; the test
    // that names a file of the gateway is found too. The pure test is not.
    assert_eq!(
        plan.commands("//platform:test"),
        ["mix test test/assets_test.exs test/direct_test.exs test/gateway_test.exs"],
        "{plan:#?}"
    );
    let notes = plan.notes("//platform:test");
    assert!(
        notes.contains("depends on //gateway, which is in another language"),
        "{notes}"
    );
    assert!(
        notes.contains("names gateway in //gateway, which changed"),
        "{notes}"
    );
    assert!(
        notes.contains("@dir (platform/lib/platform/assets.ex:2) ← names gateway/configs in //gateway, which changed"),
        "{notes}"
    );
    assert!(
        notes.contains("test/direct_test.exs: gateway/configs/a.yaml changed"),
        "{notes}"
    );
}

#[test]
fn inferred_consumers_are_selected_only_by_changes_beneath_the_path_they_name() {
    // Phase 1: a change inside the dependency but outside every directory
    // the tests name. Only the helper that names the dependency's root
    // directory covers it; configs/ and configs/a.yaml do not.
    let ws = gateway(GATEWAY_INFER, "depends_on = [\"//platform\"]\n");
    change_gateway(&ws);
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//platform:test"),
        ["mix test test/gateway_test.exs"],
        "{plan:#?}"
    );
    let notes = plan.notes("//platform:test");
    assert!(
        notes.contains("runs the tests reaching 1 definition(s) naming a path in //gateway"),
        "{notes}"
    );
    assert!(!notes.contains("gateway/configs"), "{notes}");

    // Phase 2: a new file under configs/ is covered by the directory that
    // assets.ex names and by the root, not by the test naming a.yaml.
    let ws = gateway(GATEWAY_INFER, "depends_on = [\"//platform\"]\n");
    ws.write("gateway/configs/b.yaml", "name: b\n");
    assert_eq!(
        ws.plan("test").commands("//platform:test"),
        ["mix test test/assets_test.exs test/gateway_test.exs"]
    );

    // Phase 3: the exact file, changed, selects the test that names it.
    let ws = gateway(GATEWAY_INFER, "depends_on = [\"//platform\"]\n");
    change_gateway_config(&ws);
    assert_eq!(
        ws.plan("test").commands("//platform:test"),
        ["mix test test/assets_test.exs test/direct_test.exs test/gateway_test.exs"]
    );

    // Phase 4: a deleted file still selects what names it.
    let ws = gateway(GATEWAY_INFER, "depends_on = [\"//platform\"]\n");
    fs::remove_file(ws.root().join("gateway/configs/a.yaml")).unwrap();
    assert_eq!(
        ws.plan("test").commands("//platform:test"),
        ["mix test test/assets_test.exs test/direct_test.exs test/gateway_test.exs"]
    );
}

#[test]
fn inferred_consumers_that_no_change_covers_leave_the_dependent_out() {
    // Only configs/ is named, and the change is elsewhere in the dependency:
    // no definition is selected, so the dependent does not run.
    let ws = gateway(GATEWAY_INFER, "depends_on = [\"//platform\"]\n");
    for file in ["test/support/gateway.ex", "test/gateway_test.exs"] {
        fs::remove_file(ws.root().join("platform").join(file)).unwrap();
    }
    ws.git(&["add", "-A"]);
    ws.git(&["commit", "-q", "-m", "drop the root readers"]);
    change_gateway(&ws);
    let plan = ws.plan("test");
    assert!(!plan.runs().contains(&"//platform:test"), "{plan:#?}");
}

#[test]
fn declared_files_are_selected_by_any_change_in_the_dependency() {
    let toml = "depends_on = [\"//gateway\"]\n\n[consumes.\"//gateway\"]\nfiles = [\"test/direct_test.exs\"]\n";
    let ws = gateway(toml, "depends_on = [\"//platform\"]\n");
    change_gateway(&ws);
    assert_eq!(
        ws.plan("test").commands("//platform:test"),
        ["mix test test/direct_test.exs"]
    );
}

#[test]
fn dependent_without_evidence_runs_in_full() {
    // No entry: the dependent runs in full, and says how many definitions
    // name the dependency.
    let ws = gateway(
        "depends_on = [\"//gateway\"]\n",
        "depends_on = [\"//platform\"]\n",
    );
    change_gateway(&ws);
    let plan = ws.plan("test");
    assert!(plan.commands("//platform:test").is_empty(), "{plan:#?}");
    let notes = plan.notes("//platform:test");
    assert!(notes.contains("running in full"), "{notes}");
    assert!(
        notes.contains("definition(s) of the project name a path in //gateway")
            && notes.contains("infer = true"),
        "{notes}"
    );

    // An entry that finds nothing is no evidence either.
    let ws = gateway(GATEWAY_INFER, "depends_on = [\"//platform\"]\n");
    for file in [
        "test/support/gateway.ex",
        "test/direct_test.exs",
        "lib/platform/assets.ex",
    ] {
        fs::remove_file(ws.root().join("platform").join(file)).unwrap();
    }
    ws.git(&["add", "-A"]);
    ws.git(&["commit", "-q", "-m", "drop the evidence"]);
    change_gateway(&ws);
    let notes = ws.plan("test").notes("//platform:test");
    assert!(
        notes.contains("no definition of the project names a path in //gateway")
            && notes.contains("running in full"),
        "{notes}"
    );
}

#[test]
fn declared_files_narrow_without_inference() {
    let toml = "depends_on = [\"//gateway\"]\n\n[consumes.\"//gateway\"]\nfiles = [\"test/support/*.ex\"]\n";
    let ws = gateway(toml, "depends_on = [\"//platform\"]\n");
    change_gateway(&ws);
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//platform:test"),
        ["mix test test/gateway_test.exs"],
        "{plan:#?}"
    );
    assert!(plan
        .notes("//platform:test")
        .contains("aster.toml declares platform/test/support/gateway.ex to consume //gateway"));

    // A pattern that matches nothing is not trusted.
    let toml = "depends_on = [\"//gateway\"]\n\n[consumes.\"//gateway\"]\nfiles = [\"test/support/gone.ex\"]\n";
    let ws = gateway(toml, "depends_on = [\"//platform\"]\n");
    change_gateway(&ws);
    let notes = ws.plan("test").notes("//platform:test");
    assert!(notes.contains("matches no source file"), "{notes}");
    assert!(notes.contains("running in full"), "{notes}");

    // An empty list states that nothing consumes the dependency.
    let toml = "depends_on = [\"//gateway\"]\n\n[consumes.\"//gateway\"]\nfiles = []\n";
    let ws = gateway(toml, "depends_on = [\"//platform\"]\n");
    change_gateway(&ws);
    assert!(!ws.plan("test").runs().contains(&"//platform:test"));
}

#[test]
fn shard_projects_follow_the_narrowed_dependent() {
    let ws = gateway(GATEWAY_INFER, "depends_on = [\"//platform\"]\n");
    change_gateway_config(&ws);
    let plan = ws.plan("test-ci");
    // Three files are selected: shard 1 runs them all, shard 2 is packed away.
    let commands = plan.commands("//platform-shard-1:test-ci");
    assert_eq!(commands.len(), 1, "{plan:#?}");
    let words = shell_words::split(&commands[0]).unwrap();
    assert_eq!(
        words[2],
        "cd ../platform && MIX_TEST_PARTITION=1 exec mix test \
         test/assets_test.exs test/direct_test.exs test/gateway_test.exs",
        "{plan:#?}"
    );
    assert!(
        !plan.runs().iter().any(|addr| addr.contains("shard-2")),
        "{plan:#?}"
    );
}

#[test]
fn narrowing_carries_on_to_the_dependents_of_the_dependent() {
    let ws = gateway(GATEWAY_INFER, PORTAL_INFER);
    change_gateway_config(&ws);
    // The platform's own code names the gateway, so what the platform
    // provides may differ and its dependent is affected in turn.
    let plan = ws.plan("test");
    let commands = plan.commands("//portal:test");
    assert_eq!(commands.len(), 1, "{plan:#?}");
    assert!(
        commands[0].contains("src/schema.test.ts") && !commands[0].contains("pure.test.ts"),
        "{commands:?}"
    );
    let notes = plan.notes("//portal:test");
    assert!(
        notes.contains("depends on //platform, which is in another language"),
        "{notes}"
    );

    // Without evidence the portal runs in full.
    let ws = gateway(GATEWAY_INFER, "depends_on = [\"//platform\"]\n");
    change_gateway_config(&ws);
    let plan = ws.plan("test");
    assert!(plan.commands("//portal:test").is_empty(), "{plan:#?}");
    assert!(plan
        .notes("//portal:test")
        .contains("depends on //platform, which is in another language"));
}

#[test]
fn consumes_entries_are_validated() {
    let ws = gateway(
        "depends_on = [\"//gateway\"]\n\n[consumes.\"//other\"]\ninfer = true\n",
        "",
    );
    let output = ws.aster(&["list"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("does not list in depends_on"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A Phoenix-shaped web app: two controllers behind one router, with a
/// request test for each and one test that names no path.
const WEB: &[(&str, &str)] = &[
    (
        "web/mix.exs",
        "defmodule Web.MixProject do\n  use Mix.Project\n  def project, do: [app: :web, version: \"0.1.0\"]\nend\n",
    ),
    (
        "web/lib/web/router.ex",
        "defmodule Web.Router do\n  use Web, :router\n\n  scope \"/api\", Web do\n    get \"/orders/:id\", OrderController, :show\n    get \"/users/:id\", UserController, :show\n  end\nend\n",
    ),
    (
        "web/lib/web/endpoint.ex",
        "defmodule Web.Endpoint do\n  use Phoenix.Endpoint, otp_app: :web\n\n  plug Web.Router\nend\n",
    ),
    (
        "web/lib/web/order_controller.ex",
        "defmodule Web.OrderController do\n  def show(conn, %{\"id\" => id}), do: Web.Orders.render(conn, id)\nend\n",
    ),
    (
        "web/lib/web/orders.ex",
        "defmodule Web.Orders do\n  def render(conn, id), do: {conn, id}\nend\n",
    ),
    (
        "web/lib/web/user_controller.ex",
        "defmodule Web.UserController do\n  def show(conn, %{\"id\" => id}), do: {conn, id}\nend\n",
    ),
    (
        "web/test/support/conn_case.ex",
        "defmodule Web.ConnCase do\n  use ExUnit.CaseTemplate\n\n  using do\n    quote do\n      @endpoint Web.Endpoint\n    end\n  end\nend\n",
    ),
    (
        "web/test/web/order_test.exs",
        "defmodule Web.OrderTest do\n  use Web.ConnCase\n\n  test \"shows\", %{conn: conn} do\n    assert get(conn, \"/api/orders/#{7}\")\n  end\nend\n",
    ),
    (
        "web/test/web/user_test.exs",
        "defmodule Web.UserTest do\n  use Web.ConnCase\n\n  test \"shows\", %{conn: conn} do\n    assert get(conn, \"/api/users/1\")\n  end\nend\n",
    ),
];

#[test]
fn a_controller_change_selects_the_tests_that_request_its_routes() {
    let ws = Workspace::new(WEB);
    // Two hops behind the route: the controller calls the changed function.
    ws.edit("web/lib/web/orders.ex", "{conn, id}", "{conn, id, :ok}");
    assert_eq!(
        ws.plan("test").commands("//web:test"),
        ["mix test test/web/order_test.exs"]
    );
}

#[test]
fn a_route_no_code_requests_by_path_selects_everything_behind_the_router() {
    let mut files = WEB.to_vec();
    files.retain(|(path, _)| *path != "web/test/web/order_test.exs");
    // The only test of the orders route builds its path at run time.
    files.push((
        "web/test/web/order_test.exs",
        "defmodule Web.OrderTest do\n  use Web.ConnCase\n\n  test \"shows\", %{conn: conn} do\n    assert get(conn, Enum.join([\"\", \"api\", \"orders\", \"7\"], \"/\"))\n  end\nend\n",
    ));
    let ws = Workspace::new(&files);
    ws.edit("web/lib/web/orders.ex", "{conn, id}", "{conn, id, :ok}");
    assert_eq!(
        ws.plan("test").commands("//web:test"),
        ["mix test test/web/order_test.exs test/web/user_test.exs"]
    );
}

#[test]
fn a_wrapper_in_a_project_with_its_own_code_does_not_follow_other_projects() {
    let mut files = sharded();
    // A JavaScript project whose test-ci groups its own tests with a test
    // target of the Elixir project.
    files.push((
        "tools/package.json",
        r#"{"name":"tools","scripts":{"test":"vitest run && tsc"}}"#,
    ));
    files.push((
        "tools/aster.toml",
        "[targets.test-ci]\ncommand = \"true\"\ndepends_on = [\"//self:test\", \"//shop:smoke\"]\n",
    ));
    files.push(("tools/src/a.ts", "export const a = 1;\n"));
    files.push((
        "tools/src/a.test.ts",
        "import { a } from \"./a\";\nit(\"a\", () => { expect(a).toBe(1); });\n",
    ));
    let ws = Workspace::new(&files);
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");
    let plan = ws.plan("test-ci");
    // The code-free wrapper follows the shop; the project with code does not.
    assert!(plan.runs().contains(&"//shop-smoke:test-ci"), "{plan:#?}");
    assert!(!plan.runs().contains(&"//tools:test-ci"), "{plan:#?}");
}

/// `files` with `extra` written after them, so an extra file replaces one of
/// the same name.
fn with(
    files: &[(&'static str, &'static str)],
    extra: &[(&'static str, &'static str)],
) -> Vec<(&'static str, &'static str)> {
    files.iter().chain(extra).copied().collect()
}

#[test]
fn package_script_files_follow_each_package_managers_argument_rules() {
    // Three packages whose `test` target names a different package manager.
    // npm reads arguments only after `--`; pnpm, yarn and bun would hand a
    // `--` to Vitest, which then ignores the file filters and runs the full
    // suite.
    let ws = Workspace::new(&with(
        TYPESCRIPT,
        &[
            (
                "money/aster.toml",
                "[targets.test]\ncommand = \"pnpm test\"\n",
            ),
            (
                "cart/aster.toml",
                "[targets.test]\ncommand = \"yarn run test\"\n",
            ),
            (
                "labels/aster.toml",
                "[targets.test]\ncommand = \"bun run test\"\n",
            ),
        ],
    ));
    ws.edit("money/src/math.ts", "return a + b;", "return b + a;");
    ws.edit("money/src/format.ts", "`$${n}`", "`$ ${n}`");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//money:test"),
        ["pnpm test src/format.test.ts src/math.test.ts --coverage.enabled=false"]
    );
    assert_eq!(
        plan.commands("//cart:test"),
        ["yarn run test src/total.test.ts --coverage.enabled=false"]
    );
    assert_eq!(
        plan.commands("//labels:test"),
        ["bun run test src/label.test.ts --coverage.enabled=false"]
    );

    // npm keeps the separator.
    let ws = Workspace::new(&with(
        TYPESCRIPT,
        &[(
            "money/aster.toml",
            "[targets.test]\ncommand = \"npm run test\"\n",
        )],
    ));
    ws.edit("money/src/math.ts", "return a + b;", "return b + a;");
    ws.edit("money/src/format.ts", "`$${n}`", "`$ ${n}`");
    assert_eq!(
        ws.plan("test").commands("//money:test"),
        ["npm run test -- src/format.test.ts src/math.test.ts --coverage.enabled=false"]
    );
}

#[test]
fn cargo_nextest_is_narrowed_to_the_tests_a_change_reaches() {
    let ws = Workspace::new(&with(
        RUST,
        &[(
            "shop/aster.toml",
            "[targets.test]\ncommand = \"cargo nextest run --locked\"\n",
        )],
    ));
    ws.edit(
        "shop/src/pricing.rs",
        "items.iter().sum()",
        "items.iter().sum::<u32>() + 0",
    );
    // The same selection as `cargo test`, without the doctest run nextest
    // does not do. nextest fails a filter that matches nothing, so the
    // narrowed runs pass on no tests.
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        [
            "cargo nextest run --locked --no-tests pass --lib -- --exact cart::tests::totals pricing::tests::sums",
            "cargo nextest run --locked --no-tests pass --test api -- --exact total_of_a_cart",
        ]
    );

    // A filterset already chooses tests; the command runs as written.
    ws.write(
        "shop/aster.toml",
        "[targets.test]\ncommand = \"cargo nextest run -E 'test(sum)'\"\n",
    );
    assert!(ws.plan("test").commands("//shop:test").is_empty());
}

/// Stands in for a toolchain wrapper running `cargo nextest run`: writes the
/// one JUnit file nextest's default profile writes, for the test binary the
/// arguments select, and fails the binary named by `FAIL_BINARY`.
const FAKE_NEXTEST: &str = r#"#!/bin/sh
case "$*" in
  *--lib*) binary=lib; tests="cart::tests::totals pricing::tests::sums" ;;
  *"--test api"*) binary=api; tests="total_of_a_cart" ;;
  *) echo "unexpected: $*" >&2; exit 2 ;;
esac
mkdir -p target/nextest/default
{
  echo "<testsuites><testsuite name=\"shop::$binary\">"
  for t in $tests; do
    if [ "$binary" = "$FAIL_BINARY" ]; then
      echo "<testcase classname=\"shop::$binary\" name=\"$t\"><failure message=\"boom\"/></testcase>"
    else
      echo "<testcase classname=\"shop::$binary\" name=\"$t\"/>"
    fi
  done
  echo "</testsuite></testsuites>"
} > target/nextest/default/junit.xml
[ "$binary" != "$FAIL_BINARY" ]
"#;

/// The tests one `--related --test-results` run of `//shop:test` recorded,
/// and whether the target's results are complete.
fn recorded_shop_tests(
    ws: &Workspace,
    fail_binary: &str,
) -> (Vec<String>, Option<aster_results_model::Confidence>) {
    use aster_results_model::{parse_ndjson, Record, TestOutcome};
    let results = ws.root().join("results.ndjson");
    let _ = fs::remove_file(&results);
    let output = ws.aster_with(
        &[
            "--no-cache",
            &format!("--test-results={}", results.display()),
            "affected",
            "test",
            "--base=HEAD",
            "--related",
        ],
        &[("FAIL_BINARY", Path::new(fail_binary))],
    );
    assert_eq!(
        output.status.success(),
        fail_binary.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records = parse_ndjson(&fs::read_to_string(&results).unwrap()).unwrap();
    let mut names = Vec::new();
    let mut confidence = None;
    for record in records {
        match record {
            Record::Target(target) if target.address == "//shop:test" => {
                confidence = target.confidence;
            }
            Record::Test(test) => {
                let outcome = if test.outcome == TestOutcome::Fail {
                    "fail"
                } else {
                    "pass"
                };
                names.push(format!("{} {outcome}", test.name));
            }
            _ => {}
        }
    }
    (names, confidence)
}

/// `--related` splits a nextest target into one command per test binary,
/// and each writes the same declared JUnit file. Every command's report is
/// read, and a failing command's tests are recorded although the commands
/// after it never run, so the failure can be retried, tracked or
/// quarantined.
#[cfg(unix)]
#[test]
fn a_split_target_records_each_commands_fixed_path_report() {
    // A nextest target behind a toolchain wrapper that declares the JUnit
    // file nextest writes at a fixed path in the project.
    let ws = Workspace::with_config(
        "[affected.related]\nwrappers = [\"fake-nextest\"]\n",
        &with(
            RUST,
            &[
                // As in a real repository: what one run writes (reports,
                // results, the lockfile `deps` resolves) is not a change the
                // next run must run in full for.
                (".gitignore", "target/\nCargo.lock\nresults.ndjson\n"),
                ("scripts/fake-nextest", FAKE_NEXTEST),
                (
                    "shop/aster.toml",
                    "[targets.test]\ncommand = \"../scripts/fake-nextest cargo nextest run --locked\"\n\n\
                     [targets.test.report]\nformat = \"junit\"\nfiles = [\"target/nextest/default/junit.xml\"]\n",
                ),
            ],
        ),
    );
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        ws.root().join("scripts/fake-nextest"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    ws.git(&["add", "-A"]);
    ws.git(&["commit", "-q", "-m", "executable"]);
    ws.edit(
        "shop/src/pricing.rs",
        "items.iter().sum()",
        "items.iter().sum::<u32>() + 0",
    );
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        [
            "../scripts/fake-nextest cargo nextest run --locked --no-tests pass --lib -- --exact cart::tests::totals pricing::tests::sums",
            "../scripts/fake-nextest cargo nextest run --locked --no-tests pass --test api -- --exact total_of_a_cart",
        ]
    );

    // Both binaries pass: both commands' reports are read.
    let (tests, confidence) = recorded_shop_tests(&ws, "");
    assert_eq!(
        tests,
        [
            "cart::tests::totals pass",
            "pricing::tests::sums pass",
            "total_of_a_cart pass"
        ]
    );
    assert_eq!(confidence, Some(aster_results_model::Confidence::Complete));

    // The first binary fails, so the second never runs: the failing
    // command's tests are still recorded, and the results are partial.
    let (tests, confidence) = recorded_shop_tests(&ws, "lib");
    assert_eq!(
        tests,
        ["cart::tests::totals fail", "pricing::tests::sums fail"]
    );
    assert_eq!(confidence, Some(aster_results_model::Confidence::Partial));
}

#[test]
fn configured_wrapper_programs_stay_in_front_of_the_narrowed_command() {
    let files = with(
        &with(RUST, TYPESCRIPT),
        &[
            (
                "aster.toml",
                "[affected.related]\nwrappers = [\n  \"scripts/with-toolchain\",\n  { program = \"mise\", until = \"--\" },\n]\n",
            ),
            (
                "shop/aster.toml",
                "[targets.test]\ncommand = \"RUST_LOG=off scripts/with-toolchain cargo test --locked\"\n",
            ),
            (
                "money/aster.toml",
                "[targets.test]\ncommand = \"mise exec node@24 -- vitest run\"\n",
            ),
            (
                "cart/aster.toml",
                "[targets.test]\ncommand = \"mise exec node@24 -- vitest run\"\n",
            ),
        ],
    );
    let ws = Workspace::new(&files);
    ws.edit("shop/src/pricing.rs", "amount / 5", "amount / 4");
    ws.edit("money/src/math.ts", "return a + b;", "return b + a;");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        [
            "RUST_LOG=off scripts/with-toolchain cargo test --locked --lib -- --exact pricing::tests::taxes",
            "RUST_LOG=off scripts/with-toolchain cargo test --locked --doc",
        ]
    );
    assert_eq!(
        plan.commands("//money:test"),
        ["mise exec node@24 -- vitest run src/math.test.ts --coverage.enabled=false"]
    );
    assert_eq!(
        plan.commands("//cart:test"),
        ["mise exec node@24 -- vitest run src/total.test.ts --coverage.enabled=false"]
    );

    // Without the entry the program is not known to run a test command, so
    // the target runs as written.
    ws.write("aster.toml", "");
    let plan = ws.plan("test");
    assert!(plan.commands("//shop:test").is_empty());
    assert!(plan.commands("//money:test").is_empty());
}

#[test]
fn a_root_relative_wrapper_entry_matches_the_wrapper_in_nested_projects() {
    let ws = Workspace::new(&[
        (
            "aster.toml",
            "[affected.related]\nwrappers = [\"scripts/wrap\"]\n",
        ),
        ("scripts/wrap", "#!/bin/sh\nexec \"$@\"\n"),
        (
            "libs/core/package.json",
            r#"{"name":"@libs/core","scripts":{"test":"vitest run"}}"#,
        ),
        (
            "libs/core/aster.toml",
            "[targets.test]\ncommand = \"../../scripts/wrap npx vitest run\"\n",
        ),
        (
            "libs/core/src/math.ts",
            "export function add(a: number, b: number) {\n  return a + b;\n}\n",
        ),
        (
            "libs/core/src/math.test.ts",
            "import { add } from \"./math\";\nit(\"adds\", () => { expect(add(1, 2)).toBe(3); });\n",
        ),
        (
            "libs/other/package.json",
            r#"{"name":"@libs/other","scripts":{"test":"vitest run"}}"#,
        ),
        (
            "libs/other/aster.toml",
            "[targets.test]\ncommand = \"../../scripts/wrap npx vitest run\"\n",
        ),
        (
            "libs/other/src/label.ts",
            "export function label(n: number) {\n  return String(n);\n}\n",
        ),
        (
            "libs/other/src/label.test.ts",
            "import { label } from \"./label\";\nit(\"labels\", () => { expect(label(1)).toBe(\"1\"); });\n",
        ),
    ]);
    ws.edit("libs/core/src/math.ts", "return a + b;", "return b + a;");
    ws.edit(
        "libs/other/src/label.ts",
        "return String(n);",
        "return String(n + 0);",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//libs/core:test"),
        ["../../scripts/wrap npx vitest run src/math.test.ts --coverage.enabled=false"]
    );
    assert_eq!(
        plan.commands("//libs/other:test"),
        ["../../scripts/wrap npx vitest run src/label.test.ts --coverage.enabled=false"]
    );
    assert!(!plan
        .notes("//libs/core:test")
        .contains("not a test command Aster can narrow"));
    assert!(!plan
        .notes("//libs/other:test")
        .contains("not a test command Aster can narrow"));

    let output = ws.aster(&["--json", "check", "--rule", "unnarrowable-test-command"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_str(&stdout).unwrap_or_else(|error| {
        panic!(
            "invalid JSON ({error}): {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let findings = report["findings"].as_array().expect("findings");
    assert!(
        findings.is_empty(),
        "unnarrowable-test-command reported {findings:?}"
    );
}

#[test]
fn an_invalid_wrapper_entry_is_rejected() {
    let ws = Workspace::new(&[(
        "aster.toml",
        "[affected.related]\nwrappers = [\"mise exec\"]\n",
    )]);
    let output = ws.aster(&["affected", "test", "--base=HEAD", "--related", "--dry-run"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("must be one word"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The `(files analysed, files reused)` of a `--verbose --related` run, and
/// its JSON plan.
fn analysis_run(ws: &Workspace, cache: &Path, extra: &[&str]) -> (usize, usize, String) {
    let mut args = vec![
        "--verbose",
        "affected",
        "test",
        "--base=HEAD",
        "--related",
        "--dry-run",
    ];
    args.extend(extra);
    let output = ws.aster_with(&args, &[("ASTER_CACHE_DIR", cache)]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stderr
        .lines()
        .find(|line| line.contains("source files"))
        .unwrap_or_else(|| panic!("no analysis line: {stderr}"));
    let numbers: Vec<usize> = line
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse().ok())
        .collect();
    // Lines of targets with no order between them may swap.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut sorted: Vec<&str> = stdout.lines().collect();
    sorted.sort();
    (numbers[0], numbers[1], sorted.join("\n"))
}

fn cached_entries(cache: &Path) -> usize {
    fn count(dir: &Path) -> usize {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| {
                if entry.path().is_dir() {
                    count(&entry.path())
                } else {
                    usize::from(entry.path().extension().is_some_and(|e| e == "json"))
                }
            })
            .sum()
    }
    count(&cache.join("related-facts"))
}

#[test]
fn a_warm_run_reuses_parsed_facts_and_a_changed_file_is_parsed_again() {
    let ws = Workspace::new(TYPESCRIPT);
    let cache = TempDir::new().unwrap();
    ws.edit("money/src/math.ts", "return a + b;", "return b + a;");

    // Cold: everything is parsed and stored.
    let (analysed, reused, cold) = analysis_run(&ws, cache.path(), &[]);
    assert_eq!(reused, 0);
    assert!(analysed >= 10);
    assert_eq!(cached_entries(cache.path()), analysed);

    // Warm: nothing is parsed, and the selection is the same.
    let (_, reused, warm) = analysis_run(&ws, cache.path(), &[]);
    assert_eq!(reused, analysed);
    assert_eq!(warm, cold);

    // A content change invalidates that file alone, and its old entry goes.
    ws.edit("cart/src/cart.ts", "items.length", "items.length + 0");
    let (_, reused, _) = analysis_run(&ws, cache.path(), &[]);
    assert_eq!(reused, analysed - 1);
    assert_eq!(cached_entries(cache.path()), analysed);

    // A removed file's entry is pruned.
    fs::remove_file(ws.root().join("labels/src/label.test.ts")).unwrap();
    let (_, reused, _) = analysis_run(&ws, cache.path(), &[]);
    // The deleted file is still read, from its old text, to see what used it.
    assert_eq!(reused, analysed - 1);
    assert_eq!(cached_entries(cache.path()), analysed - 1);

    // The facts of a build that is gone are removed too.
    let stale = cache.path().join("related-facts/0000000000000000/ab");
    fs::create_dir_all(&stale).unwrap();
    fs::write(stale.join("ab0.json"), "{}").unwrap();
    analysis_run(&ws, cache.path(), &[]);
    assert!(!cache.path().join("related-facts/0000000000000000").exists());

    // A damaged entry is parsed again rather than trusted.
    let entry = fs::read_dir(cache.path().join("related-facts"))
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    let damaged = fs::read_dir(&entry)
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    let file = fs::read_dir(&damaged)
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    fs::write(&file, "not json").unwrap();
    let (_, reused, _) = analysis_run(&ws, cache.path(), &[]);
    assert_eq!(reused, analysed - 2);

    // --no-cache neither reads nor writes it.
    let other = TempDir::new().unwrap();
    let (_, reused, _) = analysis_run(&ws, other.path(), &["--no-cache"]);
    assert_eq!(reused, 0);
    assert_eq!(cached_entries(other.path()), 0);
}

/// The `shop` project plus a data file that one test reads and another
/// writes a fixture over.
fn shop_with_data(writer: &str) -> Vec<(&'static str, String)> {
    let mut files: Vec<(&'static str, String)> = ELIXIR
        .iter()
        .map(|(path, content)| (*path, content.to_string()))
        .collect();
    files.push(("shop/priv/prices.json", "{}\n".into()));
    files.push((
        "shop/test/shop/reader_test.exs",
        "defmodule Shop.ReaderTest do\n  use ExUnit.Case\n\n  test \"reads\" do\n    assert File.read!(\"priv/prices.json\") == \"{}\\n\"\n  end\nend\n".into(),
    ));
    files.push(("shop/test/shop/writer_test.exs", writer.into()));
    files
}

fn workspace_of(files: &[(&'static str, String)]) -> Workspace {
    let borrowed: Vec<(&str, &str)> = files.iter().map(|(p, c)| (*p, c.as_str())).collect();
    Workspace::new(&borrowed)
}

const WRITER: &str = "defmodule Shop.WriterTest do\n  use ExUnit.Case\n\n  test \"writes a fixture\" do\n    File.write!(Path.join(System.tmp_dir!(), \"priv/prices.json\"), \"{}\")\n  end\nend\n";

#[test]
fn a_write_that_names_a_workspace_path_selects_its_test_until_it_is_annotated() {
    // Canonical proof for `aster: not-a-read`: the same data-file change, with
    // and without the comment, through the real `aster affected --related`.
    let ws = workspace_of(&shop_with_data(WRITER));
    ws.write("shop/priv/prices.json", "{\"a\": 1}\n");
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/reader_test.exs test/shop/writer_test.exs"]
    );

    let annotated = WRITER.replace(
        "    File.write!",
        "    # aster: not-a-read -- a temp fixture\n    File.write!",
    );
    let ws = workspace_of(&shop_with_data(&annotated));
    ws.write("shop/priv/prices.json", "{\"a\": 1}\n");
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/reader_test.exs"]
    );
}

#[test]
fn reads_selects_a_test_whose_paths_the_source_does_not_show() {
    let builds_the_path = "defmodule Shop.PiecewiseTest do\n  use ExUnit.Case\n\n  test \"reads\" do\n    # aster: reads shop/priv/*.json\n    File.read!(Path.join([\"priv\", name()]))\n  end\n\n  defp name, do: \"prices\" <> \".json\"\nend\n";
    let ws = workspace_of(&shop_with_data(builds_the_path));
    ws.write("shop/priv/prices.json", "{\"a\": 1}\n");
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/reader_test.exs test/shop/writer_test.exs"]
    );
}

#[test]
fn adding_or_removing_an_annotation_selects_the_test_it_belongs_to() {
    let ws = workspace_of(&shop_with_data(WRITER));
    ws.edit(
        "shop/test/shop/writer_test.exs",
        "    File.write!",
        "    # aster: not-a-read\n    File.write!",
    );
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/writer_test.exs"]
    );

    // A comment that is not an annotation stays inert.
    let ws = workspace_of(&shop_with_data(WRITER));
    ws.edit(
        "shop/test/shop/writer_test.exs",
        "    File.write!",
        "    # a plain note\n    File.write!",
    );
    assert_eq!(ws.plan("test").skipped, ["//shop:test"]);

    // Removing one is a change too.
    let annotated = WRITER.replace(
        "    File.write!",
        "    # aster: not-a-read\n    File.write!",
    );
    let ws = workspace_of(&shop_with_data(&annotated));
    ws.edit(
        "shop/test/shop/writer_test.exs",
        "    # aster: not-a-read\n",
        "",
    );
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/writer_test.exs"]
    );
}

/// `.aster/` is Aster's own state. A run must not make an unchanged tree look
/// affected when that directory is not gitignored.
#[test]
fn aster_dir_is_never_a_change() {
    let ws = Workspace::new(&[
        ("package.json", r#"{"name":"app","private":true}"#),
        ("aster.toml", "[targets.test]\ncommand = \"true\"\n"),
        ("src/app.js", "export const answer = 1;\n"),
    ]);
    assert!(
        !ws.root().join(".gitignore").exists(),
        "fixture must not gitignore .aster"
    );

    let dry_run = || {
        let output = ws.aster(&["affected", "test", "--base=HEAD", "--related", "--dry-run"]);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            output.status.success(),
            "affected failed: {stdout}\n{stderr}"
        );
        stdout
    };

    let first = dry_run();
    assert!(
        first.contains("No projects affected"),
        "clean tree selected a project: {first}"
    );

    let tested = ws.aster(&["test", "--all"]);
    assert!(
        tested.status.success(),
        "test --all failed: {}\n{}",
        String::from_utf8_lossy(&tested.stdout),
        String::from_utf8_lossy(&tested.stderr)
    );
    assert!(
        ws.root().join(".aster/logs/latest.json").is_file(),
        "test --all did not write .aster state, so a second dry-run would be vacuous"
    );
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(ws.root())
        .output()
        .unwrap();
    assert!(status.status.success());
    let porcelain = String::from_utf8_lossy(&status.stdout);
    assert!(
        porcelain.lines().any(|line| line.contains(".aster")),
        "git did not report .aster, so the ignore is untested:\n{porcelain}"
    );

    let second = dry_run();
    assert!(
        second.contains("No projects affected"),
        ".aster state selected a project:\n{second}\ngit status:\n{porcelain}"
    );

    ws.edit("src/app.js", "answer = 1", "answer = 2");
    let third = dry_run();
    assert!(
        third.contains("//:test") && third.contains("affected"),
        "source edit should still select the project: {third}"
    );
    assert!(
        !third.contains("No projects affected"),
        "source edit was ignored: {third}"
    );
}

/// Test files named in the `npm test` command for `address`, in command order.
fn npm_test_files(plan: &Plan, address: &str) -> Vec<String> {
    plan.commands(address)
        .iter()
        .flat_map(|command| command.split_whitespace())
        .filter(|part| part.ends_with(".test.js") || part.ends_with(".test.ts"))
        .map(str::to_string)
        .collect()
}

#[test]
fn js_renamed_and_namespace_reexports_reach_their_importers() {
    let package = r#"{"name":"p","type":"module","scripts":{"test":"vitest run"}}"#;
    let ws = Workspace::new(&[
        ("package.json", package),
        (
            "src/orig.js",
            "export const orig = () => \"o\";\nexport const other = () => \"x\";\n",
        ),
        (
            "src/rn.js",
            "export { orig as renamed } from \"./orig.js\";\n",
        ),
        (
            "src/ns.js",
            "import * as o from \"./orig.js\"; export { o };\n",
        ),
        (
            "src/def.js",
            "export default function build() {\n  return \"d\";\n}\n",
        ),
        (
            "src/as-default.js",
            "export { default as X } from \"./def.js\";\n",
        ),
        ("src/side.js", "export const z = () => 1;\n"),
        (
            "test/rn.test.js",
            "import { renamed } from \"../src/rn.js\";\nimport { test } from \"vitest\";\ntest(\"via rename\", () => renamed());\n",
        ),
        (
            "test/ns.test.js",
            "import { o } from \"../src/ns.js\";\nimport { test } from \"vitest\";\ntest(\"via namespace\", () => o.orig());\n",
        ),
        (
            "test/direct.test.js",
            "import { orig } from \"../src/orig.js\";\nimport { test } from \"vitest\";\ntest(\"direct\", () => orig());\n",
        ),
        (
            "test/default.test.js",
            "import { X } from \"../src/as-default.js\";\nimport { test } from \"vitest\";\ntest(\"default\", () => X());\n",
        ),
        (
            "test/side.test.js",
            "import { z } from \"../src/side.js\";\nimport { test } from \"vitest\";\ntest(\"side\", () => z());\n",
        ),
    ]);
    ws.edit("src/orig.js", "\"o\"", "\"o2\"");
    let plan = ws.plan("test");
    assert_eq!(
        npm_test_files(&plan, "//:test"),
        [
            "test/direct.test.js".to_string(),
            "test/ns.test.js".to_string(),
            "test/rn.test.js".to_string(),
        ]
    );

    // The same selection when nothing imports `orig` by name.
    let ws = Workspace::new(&[
        ("package.json", package),
        ("src/orig.js", "export const orig = () => \"o\";\n"),
        (
            "src/rn.js",
            "export { orig as renamed } from \"./orig.js\";\n",
        ),
        (
            "src/ns.js",
            "import * as o from \"./orig.js\"; export { o };\n",
        ),
        (
            "test/rn.test.js",
            "import { renamed } from \"../src/rn.js\";\nimport { test } from \"vitest\";\ntest(\"via rename\", () => renamed());\n",
        ),
        (
            "test/ns.test.js",
            "import { o } from \"../src/ns.js\";\nimport { test } from \"vitest\";\ntest(\"via namespace\", () => o.orig());\n",
        ),
    ]);
    ws.edit("src/orig.js", "\"o\"", "\"o2\"");
    let plan = ws.plan("test");
    assert_eq!(
        npm_test_files(&plan, "//:test"),
        ["test/ns.test.js".to_string(), "test/rn.test.js".to_string()]
    );

    // A default re-export follows the default export's alias.
    let ws = Workspace::new(&[
        ("package.json", package),
        (
            "src/def.js",
            "export default function build() {\n  return \"d\";\n}\n",
        ),
        (
            "src/as-default.js",
            "export { default as X } from \"./def.js\";\n",
        ),
        (
            "test/default.test.js",
            "import { X } from \"../src/as-default.js\";\nimport { test } from \"vitest\";\ntest(\"default\", () => X());\n",
        ),
        (
            "test/side.test.js",
            "import { z } from \"../src/side.js\";\nimport { test } from \"vitest\";\ntest(\"side\", () => z());\n",
        ),
        ("src/side.js", "export const z = () => 1;\n"),
    ]);
    ws.edit("src/def.js", "\"d\"", "\"d2\"");
    let plan = ws.plan("test");
    assert_eq!(
        npm_test_files(&plan, "//:test"),
        ["test/default.test.js".to_string()]
    );

    // An export the namespace test never names still selects it, and not a
    // test of another module. That over-approximation is the namespace.
    let ws = Workspace::new(&[
        ("package.json", package),
        (
            "src/orig.js",
            "export const orig = () => \"o\";\nexport const other = () => \"x\";\n",
        ),
        (
            "src/ns.js",
            "import * as o from \"./orig.js\"; export { o };\n",
        ),
        ("src/side.js", "export const z = () => 1;\n"),
        (
            "test/ns.test.js",
            "import { o } from \"../src/ns.js\";\nimport { test } from \"vitest\";\ntest(\"via namespace\", () => o.orig());\n",
        ),
        (
            "test/side.test.js",
            "import { z } from \"../src/side.js\";\nimport { test } from \"vitest\";\ntest(\"side\", () => z());\n",
        ),
    ]);
    ws.edit("src/orig.js", "\"x\"", "\"x2\"");
    let plan = ws.plan("test");
    assert_eq!(
        npm_test_files(&plan, "//:test"),
        ["test/ns.test.js".to_string()]
    );
}

/// The Elixir fixture with a project `aster.toml` declaring a wrapper and a
/// second target next to the `test` target the Mix plugin provides.
fn shop_with_targets() -> Vec<(&'static str, &'static str)> {
    let mut files = ELIXIR.to_vec();
    files.push((
        "shop/aster.toml",
        "[targets.test-ci]\ncommand = \"true\"\ndepends_on = [\"//self:test\"]\n\n[targets.check]\ncommand = \"mix credo\"\n",
    ));
    files
}

// Canonical end-to-end proof for aster.toml semantic comparison: a real
// scratch git repo, the real `aster` binary, `affected --related --dry-run`.
#[test]
fn a_comment_only_edit_of_a_project_config_selects_nothing() {
    let ws = Workspace::new(&shop_with_targets());
    // Comments, blank lines and key order are not configuration.
    ws.write(
        "shop/aster.toml",
        "# reordered and annotated\n\n[targets.check]\ncommand = \"mix credo\"\n\n[targets.test-ci]\ndepends_on = [\"//self:test\"]\ncommand = \"true\"\n",
    );
    let plan = ws.plan("test-ci");
    assert!(plan.runs().is_empty(), "{plan:#?}");
}

#[test]
fn a_changed_target_runs_as_written_while_its_sibling_stays_narrowed() {
    let ws = Workspace::new(&shop_with_targets());
    // Test code changed, so `test` is narrowed to the tests that reach it...
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");
    // ...and `test-ci` itself was redefined, so it must run as written.
    ws.edit(
        "shop/aster.toml",
        "command = \"true\"",
        "command = \"echo hi\"",
    );
    let plan = ws.plan("test-ci");
    assert!(plan.commands("//shop:test-ci").is_empty(), "{plan:#?}");
    assert!(
        plan.notes("//shop:test-ci")
            .contains("shop/aster.toml changed target test-ci; running as written"),
        "{plan:#?}"
    );
    assert!(
        !plan
            .notes("//shop:test-ci")
            .contains("changed target test;"),
        "{plan:#?}"
    );
    let output = ws.aster(&[
        "affected",
        "test-ci",
        "--base=HEAD",
        "--related",
        "--dry-run",
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("command: mix test test/shop/tax_test.exs"),
        "{stdout}"
    );
}

#[test]
fn a_changed_target_alone_leaves_the_test_target_without_work() {
    let ws = Workspace::new(&shop_with_targets());
    ws.edit("shop/aster.toml", "mix credo", "mix credo --strict");
    let plan = ws.plan("check");
    assert!(
        plan.notes("//shop:check")
            .contains("shop/aster.toml changed target check; running as written"),
        "{plan:#?}"
    );
    // The sibling test target has no test to run.
    let plan = ws.plan("test");
    assert!(plan.runs().is_empty(), "{plan:#?}");
}

#[test]
fn a_changed_project_dependency_runs_the_project_in_full() {
    let mut files = shop_with_targets();
    files.push(("lib2/package.json", r#"{"name":"lib2","private":true}"#));
    files.push(("lib2/aster.toml", "[targets.build]\ncommand = \"true\"\n"));
    let ws = Workspace::new(&files);
    ws.edit(
        "shop/aster.toml",
        "[targets.test-ci]",
        "depends_on = [\"//lib2\"]\n\n[targets.test-ci]",
    );
    let plan = ws.plan("test");
    assert!(
        plan.notes("//shop:test")
            .contains("shop/aster.toml changed"),
        "{plan:#?}"
    );
    assert!(plan.commands("//shop:test").is_empty(), "{plan:#?}");
}

const PIPELINE: &[(&str, &str)] = &[
    (
        "shop/mix.exs",
        "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
    ),
    (
        "shop/lib/pipeline.ex",
        "defmodule Shop.Pipeline do\n  def helper(x), do: x\n  def used(x), do: x\nend\n",
    ),
    (
        "shop/lib/dead.ex",
        "defmodule Shop.Dead do\n  def run(x), do: Shop.Pipeline.helper(x)\nend\n",
    ),
    (
        "shop/test/pipeline_test.exs",
        "defmodule Shop.PipelineTest do\n  use ExUnit.Case\n\n  test \"used\" do\n    assert Shop.Pipeline.used(1) == 1\n  end\nend\n",
    ),
    (
        "shop/test/other_test.exs",
        "defmodule Shop.OtherTest do\n  use ExUnit.Case\n\n  test \"other\" do\n    assert 1 == 1\n  end\nend\n",
    ),
];

/// Canonical end-to-end proof that the choice between a narrow and a full
/// run depends on the whole change, and a change nothing can observe never
/// widens it.
#[test]
fn a_change_that_reaches_no_test_selects_nothing_and_never_more_than_a_smaller_change() {
    // Setup: `helper` is called only by `Dead.run`, which no test reaches;
    // `used` is called by one test; a second test touches neither.
    //
    // Phase 1: edit only `helper`. Nothing can observe it, so the project
    // is skipped. Before, "reaches no test" ran both tests.
    let ws = Workspace::new(PIPELINE);
    ws.edit(
        "shop/lib/pipeline.ex",
        "helper(x), do: x",
        "helper(x), do: x + 0",
    );
    let plan = ws.plan("test");
    assert_eq!(plan.skipped, ["//shop:test"], "{plan:#?}");
    assert!(plan.runs().is_empty(), "{plan:#?}");

    // Phase 2: edit `used` as well. The larger change selects the one test
    // that calls `used`, which is a subset of what any smaller change ran.
    ws.edit(
        "shop/lib/pipeline.ex",
        "used(x), do: x",
        "used(x), do: x + 0",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/pipeline_test.exs"]
    );

    // Phase 3: a change the index cannot follow still runs in full. A new
    // file nothing names is data to the project, whatever else changes.
    ws.write("shop/priv/rules.json", "{}\n");
    ws.git(&["add", "-A"]);
    let plan = ws.plan("test");
    assert!(plan.commands("//shop:test").is_empty(), "{plan:#?}");
    assert!(
        plan.notes("//shop:test")
            .contains("priv/rules.json is not named by any source file"),
        "{plan:#?}"
    );
}

#[test]
fn a_reflecting_test_counts_as_reaching_the_change() {
    // Setup: a test lists the application's modules and looks for `unused`
    // on them, so a change to it reaches the test though no test names it.
    let files = [
        PIPELINE[0],
        (
            "shop/lib/a.ex",
            "defmodule Shop.A do\n  def unused(x), do: x\nend\n",
        ),
        (
            "shop/test/modules_test.exs",
            "defmodule Shop.ModulesTest do\n  use ExUnit.Case\n\n  test \"modules\" do\n    {:ok, modules} = :application.get_key(:shop, :modules)\n    assert Enum.any?(modules, &function_exported?(&1, :unused, 1))\n  end\nend\n",
        ),
        PIPELINE[4],
    ];
    let ws = Workspace::new(&files);

    // Action: edit the unused function.
    ws.edit("shop/lib/a.ex", "do: x", "do: x + 0");

    // Outcome: the reflecting test runs, and the unrelated test does not.
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//shop:test"),
        ["mix test test/modules_test.exs"]
    );
}

#[test]
fn a_message_clause_nobody_sends_selects_nothing() {
    // Setup: `:audit` is handled by a clause that no test sends. The
    // `:reset` sender is the only test.
    let files = [
        COUNTER[0],
        (
            "shop/lib/shop/counter.ex",
            "defmodule Shop.Counter do\n  use GenServer\n\n  def start_link(arg), do: GenServer.start_link(__MODULE__, arg)\n\n  def reset(pid), do: GenServer.call(pid, :reset)\n\n  @impl true\n  def handle_call(:reset, _from, _state), do: {:reply, :reset, 0}\n\n  def handle_call(:audit, _from, state), do: {:reply, state, state}\nend\n",
        ),
        COUNTER[3],
    ];
    let ws = Workspace::new(&files);

    // Action: change the `:audit` clause.
    ws.edit(
        "shop/lib/shop/counter.ex",
        "{:reply, state, state}",
        "{:reply, 1, state}",
    );

    // Outcome: no sender can reach it, so the project is skipped rather
    // than run in full.
    let plan = ws.plan("test");
    assert_eq!(plan.skipped, ["//shop:test"], "{plan:#?}");
}

#[test]
fn a_fixture_string_naming_lib_billing_ex_does_not_select_another_projects_billing_file() {
    // Setup: two projects with no dependency between them. `ledger` is
    // Elixir and owns `lib/billing.ex`. `archive` is Rust; one test writes a
    // fake review comment that mentions `lib/billing.ex` as data, one reads
    // the ledger's file for real, and one reads a file of its own project.
    let files = [
        (
            "ledger/mix.exs",
            "defmodule Ledger.MixProject do\n  use Mix.Project\n  def project, do: [app: :ledger, version: \"0.1.0\"]\nend\n",
        ),
        (
            "ledger/lib/billing.ex",
            "defmodule Ledger.Billing do\n  def total(items), do: Enum.sum(items)\nend\n",
        ),
        (
            "archive/Cargo.toml",
            "[package]\nname = \"archive\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("archive/src/lib.rs", "pub fn archived() {}\n"),
        ("archive/lib/notes.ex", "defmodule Notes do\nend\n"),
        (
            "archive/tests/comments.rs",
            "#[test]\nfn a_review_comment_fixture_is_only_data() {\n    let comment = r#\"{\"path\": \"lib/billing.ex\", \"body\": \"nit\"}\"#;\n    assert!(comment.contains(\"nit\"));\n}\n",
        ),
        (
            "archive/tests/reads_ledger.rs",
            "#[test]\nfn reads_the_ledger_source() {\n    let text = std::fs::read_to_string(\"../ledger/lib/billing.ex\").unwrap();\n    assert!(text.contains(\"Billing\"));\n}\n",
        ),
        (
            "archive/tests/reads_own.rs",
            "#[test]\nfn reads_its_own_notes() {\n    let text = std::fs::read_to_string(\"lib/notes.ex\").unwrap();\n    assert!(text.contains(\"Notes\"));\n}\n",
        ),
    ];
    let ws = Workspace::new(&files);

    // Action: the ledger's billing file changes.
    ws.edit(
        "ledger/lib/billing.ex",
        "def total",
        "@doc false\n  def probe, do: :ok\n\n  def total",
    );

    // Outcome: only the test whose path resolves to that file is selected;
    // the fixture string "lib/billing.ex" matched it by suffix before.
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//archive:test"),
        [
            "cargo test --test reads_ledger -- --exact reads_the_ledger_source",
            "cargo test --doc"
        ]
    );

    // Action: the archive's own file changes; a literal that resolves from
    // the project root still selects its reader.
    ws.git(&["checkout", "-q", "."]);
    ws.edit(
        "archive/lib/notes.ex",
        "defmodule Notes",
        "# changed\ndefmodule Notes",
    );
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//archive:test"),
        [
            "cargo test --test reads_own -- --exact reads_its_own_notes",
            "cargo test --doc"
        ]
    );
}

/// Issue layout: one test reaches `up` through `import()`, another imports it
/// statically. A change must select both, and still select the dynamic test
/// when the static importer is absent.
fn dynamic_import_workspace(ext: &str, static_importer: bool) -> Vec<(String, String)> {
    let mut files = vec![
        (
            "package.json".to_string(),
            r#"{"name":"p","type":"module","scripts":{"test":"vitest run"}}"#.to_string(),
        ),
        (
            format!("src/str.{ext}"),
            "export const up = (s) => s.toUpperCase()\n".to_string(),
        ),
        (
            format!("src/dyn.{ext}"),
            "export const lazy = () => import('./str.js')\n".to_string(),
        ),
        (
            format!("test/dyn.test.{ext}"),
            format!(
                "import {{ test, expect }} from 'vitest'\nimport {{ lazy }} from '../src/dyn.{ext}'\ntest('dyn', async () => expect((await lazy()).up('b')).toBe('B'))\n"
            ),
        ),
        // Nobody loads this module dynamically. Name-based narrowing must hold.
        (
            format!("src/plain.{ext}"),
            "export const shout = (s) => s.toUpperCase()\nexport const whisper = (s) => s.toLowerCase()\n"
                .to_string(),
        ),
        (
            format!("test/shout.test.{ext}"),
            format!(
                "import {{ shout }} from '../src/plain.{ext}'\nit('shouts', () => {{ expect(shout('a')).toBe('A'); }});\n"
            ),
        ),
        (
            format!("test/whisper.test.{ext}"),
            format!(
                "import {{ whisper }} from '../src/plain.{ext}'\nit('whispers', () => {{ expect(whisper('A')).toBe('a'); }});\n"
            ),
        ),
    ];
    if static_importer {
        files.push((
            format!("test/static.test.{ext}"),
            format!(
                "import {{ test, expect }} from 'vitest'\nimport {{ up }} from '../src/str.{ext}'\ntest('static', () => expect(up('a')).toBe('A'))\n"
            ),
        ));
    }
    files
}

fn owned(files: &[(String, String)]) -> Vec<(&str, &str)> {
    files
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect()
}

fn command_names(plan: &Plan, address: &str) -> String {
    plan.commands(address).join("\n")
}

#[test]
fn js_dynamic_import_edge_survives_a_static_importer() {
    for ext in ["js", "ts"] {
        let with_static = dynamic_import_workspace(ext, true);
        let ws = Workspace::new(&owned(&with_static));
        ws.edit(&format!("src/str.{ext}"), "toUpperCase()", "toLowerCase()");
        let plan = ws.plan("test");
        let command = command_names(&plan, "//:test");
        assert!(
            command.contains(&format!("test/dyn.test.{ext}"))
                && command.contains(&format!("test/static.test.{ext}")),
            "{ext}: both tests should be selected: {plan:#?}"
        );
        assert!(
            !command.contains("shout.test") && !command.contains("whisper.test"),
            "{ext}: an unrelated module must stay out: {plan:#?}"
        );
        let notes = plan.notes("//:test");
        assert!(
            notes.contains("lazy") && notes.contains(&format!("src/dyn.{ext}")),
            "{ext}: the dynamic import should explain the selection:\n{notes}"
        );
        let graph = ws.aster(&["graph", "--source", "--commit", "HEAD"]);
        let graph_text = String::from_utf8_lossy(&graph.stdout);
        assert!(
            graph.status.success(),
            "graph failed: {graph_text}\n{}",
            String::from_utf8_lossy(&graph.stderr)
        );
        assert!(
            graph_text.contains("lazy") && graph_text.contains(&format!("test/dyn.test.{ext}")),
            "{ext}: source graph should keep the dynamic edge:\n{graph_text}"
        );

        // Without the static importer, the dynamic test is still the one selected.
        let without_static = dynamic_import_workspace(ext, false);
        let ws = Workspace::new(&owned(&without_static));
        ws.edit(&format!("src/str.{ext}"), "toUpperCase()", "toLowerCase()");
        let plan = ws.plan("test");
        assert_eq!(
            plan.commands("//:test"),
            [format!(
                "npm test -- test/dyn.test.{ext} --coverage.enabled=false"
            )]
        );
    }

    // A module nobody loads dynamically keeps name-based narrowing.
    let files = dynamic_import_workspace("js", true);
    let ws = Workspace::new(&owned(&files));
    ws.edit("src/plain.js", "s.toUpperCase()", "s.toLocaleUpperCase()");
    let plan = ws.plan("test");
    assert_eq!(
        plan.commands("//:test"),
        ["npm test -- test/shout.test.js --coverage.enabled=false"]
    );
}

/// A pnpm workspace with two packages and an Elixir service that depends on
/// the first. The lockfile is the one pnpm v9 writes: one importer per
/// package, `packages:` and `snapshots:` for the resolved graph.
const PNPM_WORKSPACE: &[(&str, &str)] = &[
    ("pnpm-workspace.yaml", "packages:\n  - 'pkg-*'\n"),
    (
        "package.json",
        r#"{"name":"root","private":true,"packageManager":"pnpm@9.0.0"}"#,
    ),
    (
        "pkg-a/package.json",
        r#"{"name":"pkg-a","scripts":{"test":"vitest run","build":"tsc"}}"#,
    ),
    (
        "pkg-b/package.json",
        r#"{"name":"pkg-b","scripts":{"test":"vitest run","build":"tsc"}}"#,
    ),
    (
        "api/mix.exs",
        "defmodule Api.MixProject do\n  use Mix.Project\n  def project, do: [app: :api, version: \"0.1.0\"]\nend\n",
    ),
    ("api/aster.toml", "depends_on = [\"//pkg-a\"]\n"),
    (
        "api/test/api_test.exs",
        "defmodule ApiTest do\n  use ExUnit.Case\n  test \"ok\" do\n    assert true\n  end\nend\n",
    ),
    (
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'

settings:
  autoInstallPeers: true

importers:

  .: {}

  pkg-a:
    dependencies:
      left-pad:
        specifier: ^1.0.0
        version: 1.0.0

  pkg-b:
    dependencies:
      wrapper:
        specifier: ^1.0.0
        version: 1.0.0
      right-pad:
        specifier: ^1.0.0
        version: 1.0.0

packages:

  left-pad@1.0.0:
    resolution: {integrity: sha512-aaa}

  right-pad@1.0.0:
    resolution: {integrity: sha512-bbb}

  wrapper@1.0.0:
    resolution: {integrity: sha512-ccc}

snapshots:

  left-pad@1.0.0: {}

  right-pad@1.0.0: {}

  wrapper@1.0.0:
    dependencies:
      left-pad: 1.0.0
",
    ),
];

/// An edit to `pnpm-workspace.yaml` reaches the root and the packages it
/// lists. A project it does not list resolves modules from the root's
/// `node_modules`, so a setting change reaches it too unless it is installed
/// on its own (its own lockfile); a change to the package list alone does not.
#[test]
fn a_pnpm_workspace_edit_runs_only_the_packages_it_can_reach() {
    // Setup: the workspace lists `pkg-*`; `wrapper` has a package.json so
    // Aster discovers it, but no pattern lists it and it has no install of
    // its own; `standalone` is unlisted with its own lockfile.
    let ws = Workspace::new(PNPM_WORKSPACE);
    ws.write(
        "wrapper/package.json",
        r#"{"name":"wrapper","scripts":{"test":"vitest run"}}"#,
    );
    ws.write(
        "standalone/package.json",
        r#"{"name":"standalone","scripts":{"test":"vitest run"}}"#,
    );
    ws.write("standalone/pnpm-lock.yaml", "lockfileVersion: '9.0'\n");
    ws.git(&["add", "-A"]);
    ws.git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.com",
        "commit",
        "-q",
        "-m",
        "wrapper",
    ]);

    // Action 1: a setting changes (an override applies to every package).
    ws.write(
        "pnpm-workspace.yaml",
        "packages:\n  - 'pkg-*'\noverrides:\n  left-pad: 1.0.1\n",
    );
    let plan = ws.plan("test");
    // Outcome: both listed packages run in full, and so does the unlisted
    // wrapper that resolves from the root install; the standalone one does not.
    assert!(plan.targets.contains_key("//pkg-a:test"), "{plan:#?}");
    assert!(plan.targets.contains_key("//pkg-b:test"), "{plan:#?}");
    assert!(
        plan.notes("//pkg-a:test")
            .contains("pnpm-workspace.yaml changed; running in full"),
        "{plan:#?}"
    );
    assert!(plan.targets.contains_key("//wrapper:test"), "{plan:#?}");
    assert!(!plan.targets.contains_key("//standalone:test"), "{plan:#?}");

    // Action 2: only the package list changes, by adding a package.
    ws.git(&["checkout", "-q", "pnpm-workspace.yaml"]);
    ws.write(
        "pnpm-workspace.yaml",
        "packages:\n  - 'pkg-*'\n  - 'extra'\n",
    );
    ws.write(
        "extra/package.json",
        r#"{"name":"extra","scripts":{"test":"vitest run"}}"#,
    );
    let plan = ws.plan("test");
    // Outcome: the new member runs; members whose membership did not change
    // keep their selection (the lockfile decides whether they install anew).
    assert!(plan.targets.contains_key("//extra:test"), "{plan:#?}");
    assert!(!plan.targets.contains_key("//pkg-a:test"), "{plan:#?}");
    assert!(!plan.targets.contains_key("//pkg-b:test"), "{plan:#?}");
    assert!(!plan.targets.contains_key("//wrapper:test"), "{plan:#?}");
    assert!(!plan.targets.contains_key("//standalone:test"), "{plan:#?}");

    // Fail closed: a workspace file this parser finds no list in could list
    // anything, so every project runs.
    ws.write("pnpm-workspace.yaml", "# emptied\n");
    let plan = ws.plan("test");
    assert!(plan.targets.contains_key("//pkg-a:test"), "{plan:#?}");
    assert!(plan.targets.contains_key("//wrapper:test"), "{plan:#?}");
}

/// Bumping a package that one workspace project resolves must run that
/// project and what depends on it, not the whole workspace.
#[test]
fn a_pnpm_lockfile_edit_runs_only_the_projects_whose_importers_it_changes() {
    // Setup: two Node projects in one pnpm workspace and an Elixir service
    // whose `depends_on` points at pkg-a only.
    let ws = Workspace::new(PNPM_WORKSPACE);

    // Action 1: the lockfile changes only pkg-a's importer entry (a new
    // pinned version of its own direct dependency).
    ws.edit(
        "pnpm-lock.yaml",
        "specifier: ^1.0.0\n        version: 1.0.0\n\n  pkg-b",
        "specifier: ^1.0.0\n        version: 1.0.1\n\n  pkg-b",
    );
    let plan = ws.plan("test");
    // Outcome: pkg-a runs in full for that reason, its Elixir dependent
    // follows, and pkg-b is not touched by the lockfile.
    assert!(plan.targets.contains_key("//pkg-a:test"), "{plan:#?}");
    assert!(plan.targets.contains_key("//api:test"), "{plan:#?}");
    assert!(!plan.targets.contains_key("//pkg-b:test"), "{plan:#?}");
    assert!(plan
        .notes("//pkg-a:test")
        .contains("pnpm-lock.yaml changed: importer pkg-a changed"));

    // Action 2: restore, then change a transitive package's resolution.
    // left-pad is direct for pkg-a and reached through `wrapper` by pkg-b.
    ws.git(&["checkout", "-q", "pnpm-lock.yaml"]);
    ws.edit("pnpm-lock.yaml", "sha512-aaa", "sha512-zzz");
    let plan = ws.plan("test");
    // Outcome: both importers reach it.
    assert!(plan.targets.contains_key("//pkg-a:test"), "{plan:#?}");
    assert!(plan.targets.contains_key("//pkg-b:test"), "{plan:#?}");

    // Action 3: a package only pkg-b resolves.
    ws.git(&["checkout", "-q", "pnpm-lock.yaml"]);
    ws.edit("pnpm-lock.yaml", "sha512-bbb", "sha512-yyy");
    let plan = ws.plan("test");
    // Outcome: pkg-b alone; the Elixir service depends on pkg-a, not pkg-b.
    assert!(plan.targets.contains_key("//pkg-b:test"), "{plan:#?}");
    assert!(!plan.targets.contains_key("//pkg-a:test"), "{plan:#?}");
    assert!(!plan.targets.contains_key("//api:test"), "{plan:#?}");

    // Fail closed: a workspace-wide setting can change every resolution,
    // so every project runs in full.
    ws.git(&["checkout", "-q", "pnpm-lock.yaml"]);
    ws.edit(
        "pnpm-lock.yaml",
        "autoInstallPeers: true",
        "autoInstallPeers: false",
    );
    let plan = ws.plan("test");
    assert!(plan.targets.contains_key("//pkg-a:test"), "{plan:#?}");
    assert!(plan.targets.contains_key("//pkg-b:test"), "{plan:#?}");
    assert!(plan
        .notes("//pkg-b:test")
        .contains("pnpm-lock.yaml changed; running in full"));

    // Fail closed: a lockfile this parser cannot read.
    ws.git(&["checkout", "-q", "pnpm-lock.yaml"]);
    ws.write("pnpm-lock.yaml", "importers:\n\tbroken\n");
    let plan = ws.plan("test");
    assert!(plan.targets.contains_key("//pkg-a:test"), "{plan:#?}");
    assert!(plan.targets.contains_key("//pkg-b:test"), "{plan:#?}");
}

/// A dry-run plan with the order a run does not promise (targets within a
/// level, changed files) removed, so two plans compare equal when they
/// select the same targets with the same commands.
#[cfg(unix)]
fn normalized(stdout: &[u8]) -> Value {
    let mut plan: Value = serde_json::from_slice(stdout).unwrap();
    if let Some(targets) = plan["targets"].as_array_mut() {
        for target in targets.iter_mut() {
            if let Some(files) = target["files"].as_array_mut() {
                files.sort_by_key(|file| file.to_string());
            }
        }
        targets.sort_by_key(|target| target["address"].to_string());
    }
    plan
}

/// The Elixir fixture with a lane over `//shop` and a `test` target that
/// records the files it was given, with the source change `edit` makes.
#[cfg(unix)]
fn recording_shop() -> Workspace {
    use std::os::unix::fs::PermissionsExt;

    let mut files = ELIXIR.to_vec();
    files.push((
        "shop/aster.toml",
        "[targets.deps]\ncommand = \"true\"\n\n[targets.test]\ncommand = \"./record.sh {files}\"\ncapabilities = [\"files_list\"]\n",
    ));
    files.push((
        "shop/record.sh",
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > ran.txt\n",
    ));
    let ws = Workspace::with_config("[affected.lanes.shop]\ninclude = [\"//shop\"]\n", &files);
    let script = ws.root().join("shop/record.sh");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    ws.git(&["commit", "-qam", "executable"]);
    ws.edit(
        "shop/lib/shop/pricing.ex",
        "Enum.sum(items)",
        "Enum.sum(items) + 0",
    );
    ws
}

#[cfg(unix)]
#[test]
fn a_replayed_lane_plans_and_runs_what_the_analysis_does() {
    let ws = recording_shop();
    // Under .aster/, which is never a change; elsewhere in the tree the
    // plan file would be an untracked file and a change itself.
    let plan_file = ws.root().join(".aster/plan.json");
    let plan_path = plan_file.to_str().unwrap();
    let related = ["--base=HEAD", "--related", "--no-cache", "--lane=shop"];
    let run = |extra: &[&str]| {
        let mut args = vec!["--json", "affected", "test"];
        args.extend(related);
        args.extend(extra);
        let output = ws.aster(&args);
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    };

    // Plan once, writing the plan the analysis made.
    let fresh = run(&["--dry-run", "--plan-out", plan_path]);
    assert!(plan_file.exists());

    // The replay prints the same plan, narrowed command included, and says
    // so on stderr.
    let replayed = run(&["--dry-run", "--plan-in", plan_path]);
    assert_eq!(
        normalized(&replayed.stdout),
        normalized(&fresh.stdout),
        "the replay prints the plan the analysis printed"
    );
    let stderr = String::from_utf8_lossy(&replayed.stderr);
    assert!(stderr.contains("replaying lane 'shop'"), "{stderr}");
    assert!(stderr.contains("(replayed plan)"), "{stderr}");
    assert!(
        String::from_utf8_lossy(&fresh.stdout).contains("test/shop/cart_test.exs"),
        "the plan holds the narrowed command"
    );

    // Running from the plan executes the narrowed command, not the whole
    // suite.
    run(&["--plan-in", plan_path]);
    let ran = fs::read_to_string(ws.root().join("shop/ran.txt")).unwrap();
    assert_eq!(ran.trim(), "test/shop/cart_test.exs");
}

#[cfg(unix)]
#[test]
fn a_plan_made_for_another_change_is_not_replayed() {
    let ws = recording_shop();
    // Under .aster/, which is never a change; elsewhere in the tree the
    // plan file would be an untracked file and a change itself.
    let plan_file = ws.root().join(".aster/plan.json");
    let plan_path = plan_file.to_str().unwrap();
    let args = |extra: &[&str]| {
        let mut args = vec![
            "--json",
            "affected",
            "test",
            "--base=HEAD",
            "--related",
            "--no-cache",
            "--lane=shop",
        ];
        args.extend(extra);
        ws.aster(&args)
    };
    assert!(args(&["--dry-run", "--plan-out", plan_path])
        .status
        .success());

    // A second source change after the plan: the stored selection no longer
    // describes the tree, so the analysis runs and sees both changes.
    ws.edit("shop/lib/shop/pricing.ex", "amount * 0.2", "amount * 0.25");
    let fresh = args(&["--dry-run"]);
    let replay = args(&["--dry-run", "--plan-in", plan_path]);
    assert_eq!(normalized(&fresh.stdout), normalized(&replay.stdout));
    let stderr = String::from_utf8_lossy(&replay.stderr);
    assert!(stderr.contains("changed files differs"), "{stderr}");
    assert!(!stderr.contains("replaying lane"), "{stderr}");
    assert!(String::from_utf8_lossy(&replay.stdout).contains("tax_test.exs"));
}

/// A comment before a definition is classified as that definition even
/// though the definition's span starts on the next line.
#[test]
fn an_annotation_comment_before_a_definition_selects_that_definition() {
    let ws = Workspace::new(&[
        (
            "shop/mix.exs",
            "defmodule Shop.MixProject do\n  use Mix.Project\n  def project, do: [app: :shop, version: \"0.1.0\"]\nend\n",
        ),
        (
            "shop/test/shop/writer_test.exs",
            "defmodule Shop.WriterTest do\n  use ExUnit.Case\n\n  # aster: reads shop/priv/prices.json\n  test \"writes\" do\n    File.write!(\"priv/prices.json\", \"{}\")\n  end\nend\n",
        ),
        (
            "shop/test/shop/other_test.exs",
            "defmodule Shop.OtherTest do\n  use ExUnit.Case\n\n  test \"other\" do\n    assert true\n  end\nend\n",
        ),
    ]);
    ws.edit(
        "shop/test/shop/writer_test.exs",
        "# aster: reads shop/priv/prices.json",
        "# aster: reads shop/priv/*.json",
    );
    assert_eq!(
        ws.plan("test").commands("//shop:test"),
        ["mix test test/shop/writer_test.exs"]
    );
}

/// Issue: two exports on one line. Changing `b` must select `b`'s test.
#[test]
fn two_definitions_on_one_line_are_both_changed() {
    let ws = Workspace::new(&[
        (
            "pkg/package.json",
            r#"{"name":"pkg","scripts":{"test":"vitest run"}}"#,
        ),
        (
            "pkg/src/m.js",
            "export const a = () => 1; export const b = () => 2\n",
        ),
        (
            "pkg/test/a.test.js",
            "import { a } from \"../src/m\";\nit(\"a\", () => { expect(a()).toBe(1); });\n",
        ),
        (
            "pkg/test/b.test.js",
            "import { b } from \"../src/m\";\nit(\"b\", () => { expect(b()).toBe(2); });\n",
        ),
    ]);
    ws.edit("pkg/src/m.js", "() => 2", "() => 3");
    let plan = ws.plan("test");
    let commands = plan.commands("//pkg:test");
    assert_eq!(commands.len(), 1, "{commands:?}");
    assert!(
        commands[0].starts_with("npm test") && commands[0].contains("test/b.test.js"),
        "b's test missing from {commands:?}"
    );
}

#[test]
fn removing_the_second_definition_on_a_shared_line_reaches_its_tests() {
    let ws = Workspace::new(&[
        (
            "pkg/package.json",
            r#"{"name":"pkg","scripts":{"test":"vitest run"}}"#,
        ),
        (
            "pkg/src/m.js",
            "export const a = () => 1; export const b = () => 2\n",
        ),
        (
            "pkg/test/a.test.js",
            "import { a } from \"../src/m\";\nit(\"a\", () => { expect(a()).toBe(1); });\n",
        ),
        (
            "pkg/test/b.test.js",
            "import { b } from \"../src/m\";\nit(\"b\", () => { expect(b()).toBe(2); });\n",
        ),
    ]);
    ws.edit(
        "pkg/src/m.js",
        "export const a = () => 1; export const b = () => 2",
        "export const a = () => 1;",
    );
    let plan = ws.plan("test");
    let commands = plan.commands("//pkg:test");
    assert_eq!(commands.len(), 1, "{commands:?}");
    assert!(
        commands[0].starts_with("npm test") && commands[0].contains("test/b.test.js"),
        "b's test missing from {commands:?}"
    );
}
