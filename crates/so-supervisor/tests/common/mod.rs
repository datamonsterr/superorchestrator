#![allow(dead_code, clippy::unwrap_used)]
//! Shared setup for the supervisor integration tests: the scripted fake harness behind
//! claude accounts, an in-process supervisor and a real git repository.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Value, json};
use so_accounts::HostEnv;
use so_core::config::Level;
use so_core::proto::{
    METHOD_GET_RUN, METHOD_SPAWN_AGENT, METHOD_WAIT_AGENT, RunRef, RunView, SpawnParams,
    SpawnResult, WaitParams, WaitResult,
};
use so_core::{Config, Harness, Paths, Platform, RunState, SessionKind, new_id};
use so_store::{RunRow, SessionRow, Store};
use so_supervisor::{
    ClientError, Supervisor, SupervisorClient, SupervisorHandle, SupervisorOptions,
    default_handlers,
};
use tempfile::TempDir;

pub const TRANSCRIPT: &str =
    include_str!("../../../so-harness/tests/fixtures/claude/transcript.jsonl");
pub const PROMPT: &str = "do the task";
/// Generous safety-net timeout for supervisor integration test waits under heavy machine load.
pub const WAIT_TIMEOUT: Duration = Duration::from_secs(60);
pub const WAIT_TIMEOUT_MS: u64 = 60_000;

/// Polls `cond` at `interval` until it returns `Some(T)` or `WAIT_TIMEOUT` elapses,
/// panicking with `msg()` if the deadline is reached.
pub async fn poll_until<T, F, Fut>(
    interval: Duration,
    mut cond: F,
    msg: impl FnOnce() -> String,
) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        if let Some(v) = cond().await {
            return v;
        }
        assert!(tokio::time::Instant::now() < deadline, "{}", msg());
        tokio::time::sleep(interval).await;
    }
}

/// Builds a `test-support` binary of `so-harness` and returns the executable path Cargo
/// reports for it. Reading Cargo's JSON output is target-aware: integration tests can run
/// from a build directory (`target/debug/build/...`) or with a target directory unrelated
/// to `current_exe()`, so guessing the path from the running test is not reliable.
pub fn harness_bin(bin: &str) -> PathBuf {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args([
            "build",
            "-p",
            "so-harness",
            "--features",
            "test-support",
            "--bin",
            bin,
            "--message-format=json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "cargo build --bin {bin} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    for line in stdout.lines() {
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if msg["reason"].as_str() != Some("compiler-artifact")
            || msg["target"]["name"].as_str() != Some(bin)
        {
            continue;
        }
        if let Some(exe) = msg["executable"].as_str() {
            let path = PathBuf::from(exe);
            assert!(
                path.exists(),
                "cargo reported {bin} at {} but it is missing",
                path.display()
            );
            return path;
        }
    }
    panic!("cargo build --bin {bin} reported no executable:\n{stdout}");
}

/// The scripted fake harness behind claude accounts. Each test binary builds it once.
pub fn fake_harness() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| harness_bin("fake-harness")).clone()
}

/// The scripted fake Codex app-server, used by codex accounts on Linux.
pub fn fake_codex() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| harness_bin("fake-codex")).clone()
}

/// Lines of the first recorded claude turn (up to and including its `result`).
pub fn first_turn() -> Vec<Value> {
    let mut out = Vec::new();
    for l in TRANSCRIPT.lines() {
        let v: Value = serde_json::from_str(l).unwrap();
        if v["dir"] != "in" {
            continue;
        }
        let msg = v["msg"].clone();
        let last = msg["type"] == "result";
        out.push(msg);
        if last {
            break;
        }
    }
    out
}

pub fn script(steps: &[Value]) -> String {
    steps.iter().map(|s| format!("{s}\n")).collect()
}

pub fn stdout_steps(msgs: &[Value]) -> Vec<Value> {
    msgs.iter().map(|m| json!({"stdout": m})).collect()
}

/// A successful turn after the prompt was read.
pub fn ok_script(extra_before: &[Value]) -> String {
    let mut steps = vec![json!({"expect_stdin_contains": PROMPT})];
    steps.extend_from_slice(extra_before);
    steps.extend(stdout_steps(&first_turn()));
    script(&steps)
}

pub fn result_msg(extra: Value) -> Value {
    let mut base = json!({
        "type": "result", "subtype": "success", "is_error": false, "result": "done",
        "session_id": "11111111-2222-7333-8444-555555555555", "total_cost_usd": 0.01,
        "usage": {"input_tokens": 3, "output_tokens": 4},
    });
    base.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    base
}

pub fn init_msg() -> Value {
    json!({"type": "system", "subtype": "init", "session_id": "11111111-2222-7333-8444-555555555555"})
}

pub struct Env {
    pub dir: TempDir,
    pub paths: Paths,
    pub sock: PathBuf,
    pub repo: PathBuf,
    pub home: PathBuf,
    pub config: Config,
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = so_supervisor::runs::worktree::git_command(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

impl Env {
    pub fn new() -> Env {
        let dir = tempfile::Builder::new()
            .prefix("so-")
            .tempdir_in("/tmp")
            .unwrap();
        let cfg = dir.path().join("cfg");
        let repo = dir.path().join("repo");
        let home = dir.path().join("home");
        for d in [&cfg, &repo, &home] {
            std::fs::create_dir_all(d).unwrap();
        }
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.com"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let sock = dir.path().join("run/s.sock");
        let mut config = Config::default();
        config.router.clef.key_file = dir
            .path()
            .join("no-cloudflare.env")
            .to_string_lossy()
            .into_owned();
        // The supervisor strips its children's environment. Under `cargo llvm-cov` the
        // instrumented fake harness would then write `default_*.profraw` into its cwd
        // (the run worktree) and dirty it, so pass the profile path through.
        config.accounts.pass_env = vec!["LLVM_PROFILE_FILE".into()];
        config.report.key_file = dir.path().join("no-cloudflare.env").display().to_string();
        Env {
            paths: Paths::from_dir(cfg),
            sock,
            repo,
            home,
            config,
            dir,
        }
    }

    /// A claude account whose binary replays `script`.
    pub fn account(&self, name: &str, cap: u32, script_text: &str) {
        self.account_of(name, "claude", cap, script_text);
    }

    /// An agy account (with its `.gemini` dir) whose binary replays `script`. Linux only:
    /// macOS allows one agy account (ADR-0005, SPEC 6.4).
    #[cfg(target_os = "linux")]
    pub fn agy_account(&self, name: &str, cap: u32, script_text: &str) {
        std::fs::create_dir_all(self.home.join(format!(".{name}")).join(".gemini")).unwrap();
        self.account_of(name, "agy", cap, script_text);
    }

    pub fn account_of(&self, name: &str, harness: &str, cap: u32, script_text: &str) {
        let script_path = self.dir.path().join(format!("{name}.jsonl"));
        std::fs::write(&script_path, script_text).unwrap();
        let wrapper = self.dir.path().join(format!("{name}.sh"));
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport FAKE_HARNESS_SCRIPT={}\nexport FAKE_HARNESS_LOG={}\nexec {} \"$@\"\n",
                script_path.display(),
                self.launch_log(name).display(),
                fake_harness().display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir_all(self.paths.accounts_dir()).unwrap();
        std::fs::write(
            self.paths.account_file(name),
            format!(
                "name = \"{name}\"\nharness = \"{harness}\"\nhome = \"{}\"\nbinary = \"{}\"\ncap = {cap}\n",
                self.home.join(format!(".{name}")).display(),
                wrapper.display()
            ),
        )
        .unwrap();
    }

    /// An account of `harness` whose binary is the executable `binary`.
    pub fn account_with_binary(&self, name: &str, harness: &str, cap: u32, binary: &Path) {
        std::fs::create_dir_all(self.home.join(format!(".{name}"))).unwrap();
        std::fs::create_dir_all(self.paths.accounts_dir()).unwrap();
        std::fs::write(
            self.paths.account_file(name),
            format!(
                "name = \"{name}\"\nharness = \"{harness}\"\nhome = \"{}\"\nbinary = \"{}\"\ncap = {cap}\n",
                self.home.join(format!(".{name}")).display(),
                binary.display()
            ),
        )
        .unwrap();
    }

    /// An executable script that exits 0, written into the test dir. Stand-in binaries
    /// for accounts whose runs only need to start (`/bin/true` is not portable).
    pub fn noop_binary(&self, name: &str) -> PathBuf {
        let path = self.dir.path().join(format!("{name}-noop.sh"));
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Where the fake harness of `name` records each launch (argv and env keys).
    pub fn launch_log(&self, name: &str) -> PathBuf {
        self.dir.path().join(format!("{name}.log"))
    }

    /// The `argv` of every launch of the account's harness, oldest first.
    pub fn launches(&self, name: &str) -> Vec<Vec<String>> {
        self.log_records(name)
            .into_iter()
            .filter_map(|v| {
                v["argv"].as_array().map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
            })
            .collect()
    }

    /// Every line the fake harness of `name` read from its stdin (prompts and messages).
    pub fn stdin_lines(&self, name: &str) -> Vec<String> {
        self.log_records(name)
            .into_iter()
            .filter_map(|v| v["stdin"].as_str().map(String::from))
            .collect()
    }

    /// Polls (bounded) until the fake harness of `name` has read at least `min` stdin
    /// lines, then returns them. The harness writes its log after the run is already
    /// `Running`, so a read right after a state change can come up empty.
    pub async fn wait_stdin_lines(&self, name: &str, min: usize) -> Vec<String> {
        poll_until(
            Duration::from_millis(25),
            || async {
                let said = self.stdin_lines(name);
                (said.len() >= min).then_some(said)
            },
            || {
                format!(
                    "{name} never read {min} stdin line(s) within {WAIT_TIMEOUT:?}: {:?}",
                    self.stdin_lines(name)
                )
            },
        )
        .await
    }

    /// The complete JSON lines of the launch log; a partial trailing line (the fake
    /// harness may still be writing) is ignored.
    fn log_records(&self, name: &str) -> Vec<Value> {
        let text = std::fs::read_to_string(self.launch_log(name)).unwrap_or_default();
        let complete = match text.rfind('\n') {
            Some(i) => &text[..=i],
            None => "",
        };
        complete
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect()
    }

    pub fn set_enabled(&self, name: &str, enabled: bool) {
        let path = self.paths.account_file(name);
        let text = std::fs::read_to_string(&path).unwrap();
        let text: String = text
            .lines()
            .filter(|l| !l.starts_with("enabled"))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(path, format!("{text}enabled = {enabled}\n")).unwrap();
    }

    pub fn store(&self) -> Store {
        Store::open(self.paths.state_db()).unwrap()
    }

    pub async fn start(&self) -> SupervisorHandle {
        self.start_reaping(Duration::from_secs(30)).await
    }

    /// Like [`Env::start`], ending dead interactive sessions every `reap`.
    pub async fn start_reaping(&self, reap: Duration) -> SupervisorHandle {
        let host = HostEnv {
            home: self.home.clone(),
            path_var: Some("/usr/bin:/bin".into()),
            platform: Platform::current(),
        };
        let opts =
            SupervisorOptions::new(self.paths.clone(), self.config.clone(), self.sock.clone())
                .with_idle_exit(Duration::from_secs(600))
                .with_reap_interval(reap)
                .with_host(host)
                .with_setup(default_handlers);
        Supervisor::start(opts).await.unwrap()
    }

    pub async fn client(&self, h: &SupervisorHandle) -> SupervisorClient {
        let c = SupervisorClient::connect(h.socket_path()).await.unwrap();
        c.hello("test", self.repo.to_str().unwrap(), None, None)
            .await
            .unwrap();
        c
    }

    pub async fn inspect_client(&self, h: &SupervisorHandle) -> SupervisorClient {
        let c = SupervisorClient::connect(h.socket_path()).await.unwrap();
        c.hello_inspect("test-operator", self.repo.to_str().unwrap(), None)
            .await
            .unwrap();
        c
    }

    pub fn spawn_params(&self, account: &str) -> SpawnParams {
        SpawnParams {
            prompt: Some(PROMPT.into()),
            harness: Some("claude".into()),
            account: Some(account.into()),
            cwd: Some(self.repo.to_str().unwrap().into()),
            ..SpawnParams::default()
        }
    }
}

/// One level over the whole complexity range that lists `refs` (model refs, in preference
/// order). Assign it to `config.router.levels`.
pub fn levels(refs: &[&str]) -> Vec<Level> {
    vec![level("all", 0, 100, refs)]
}

/// A level spanning `min..=max` that lists `refs`.
pub fn level(name: &str, min: u8, max: u8, refs: &[&str]) -> Level {
    Level {
        name: name.into(),
        min,
        max,
        tier: None,
        models: refs.iter().map(|r| r.parse().unwrap()).collect(),
        families: std::collections::BTreeMap::new(),
    }
}

pub async fn spawn(c: &SupervisorClient, p: SpawnParams) -> SpawnResult {
    c.call(METHOD_SPAWN_AGENT, p).await.unwrap()
}

pub async fn wait_for(c: &SupervisorClient, run: &str) -> WaitResult {
    c.call(
        METHOD_WAIT_AGENT,
        WaitParams {
            runs: vec![run.into()],
            timeout_ms: Some(WAIT_TIMEOUT_MS),
            include_progress: true,
            verbose: false,
        },
    )
    .await
    .unwrap()
}

pub async fn view(c: &SupervisorClient, run: &str) -> RunView {
    c.call(METHOD_GET_RUN, RunRef { run: run.into() })
        .await
        .unwrap()
}

pub async fn wait_state(c: &SupervisorClient, run: &str, want: RunState) -> RunView {
    poll_until(
        Duration::from_millis(25),
        || async {
            let v = view(c, run).await;
            (v.state == want).then_some(v)
        },
        || format!("run {run} never reached {want} within {WAIT_TIMEOUT:?}"),
    )
    .await
}

pub fn types(v: &RunView) -> Vec<&'static str> {
    v.recent_events
        .iter()
        .map(|e| e.event_type.as_str())
        .collect()
}

pub fn rpc_code(e: ClientError) -> i64 {
    match e {
        ClientError::Rpc(r) => r.code,
        other => panic!("expected rpc error, got {other:?}"),
    }
}

/// A session with one run of the given depth and state, written straight to the store.
pub fn insert_session_and_run(store: &Store, depth: i64, state: RunState) -> RunRow {
    insert_session_and_run_in(store, depth, state, &std::env::current_dir().unwrap())
}

pub fn insert_session_and_run_in(store: &Store, depth: i64, state: RunState, cwd: &Path) -> RunRow {
    let session = SessionRow {
        id: new_id(),
        kind: SessionKind::Orchestrator,
        client: "t".into(),
        cwd: None,
        account: None,
        pid: None,
        started_at: chrono::Utc::now(),
        ended_at: None,
        status: "active".into(),
    };
    store.insert_session(&session).unwrap();
    let row = RunRow {
        id: new_id(),
        session_id: session.id,
        parent_run_id: None,
        depth,
        name: None,
        agent: None,
        choice_id: None,
        harness: Harness::Claude,
        account: None,
        model: None,
        effort: None,
        cwd: Some(cwd.to_string_lossy().into_owned()),
        worktree_path: None,
        branch: None,
        native_session_id: None,
        state,
        review: false,
        output_schema: None,
        result_json: None,
        checkpoints_json: None,
        report_json: None,
        error_kind: None,
        prompt: None,
        isolation: so_core::Isolation::None,
        max_turns: None,
        worktree_base: None,
        worktree_repo: None,
        timeout_ms: None,
        created_at: chrono::Utc::now(),
        started_at: None,
        finished_at: None,
    };
    store.insert_run(&row).unwrap();
    row
}

/// Gives a manually inserted fixture the identity a real enqueue would create.
pub fn seed_run_identity(store: &Store, paths: &Paths, run: &str) {
    // Hash independently of production code to check the persisted SHA-256 contract.
    use sha2::{Digest, Sha256};
    let dir = paths.run_dir(run);
    std::fs::create_dir_all(&dir).unwrap();
    let token = "test-only-run-token";
    std::fs::write(dir.join("rpc-token"), token).unwrap();
    store
        .set_run_token_hash(run, &Sha256::digest(token.as_bytes()))
        .unwrap();
}

/// Authenticates a test run, using its real spawn token where available.
pub async fn hello_run(
    c: &SupervisorClient,
    store: &Store,
    paths: &Paths,
    run: &str,
) -> so_core::proto::HelloResult {
    // Hash independently of production code to check the persisted SHA-256 contract.
    use sha2::{Digest, Sha256};
    let token =
        std::fs::read_to_string(paths.run_dir(run).join("rpc-token")).unwrap_or_else(|_| {
            assert!(
                store.get_run_token_hash(run).unwrap().is_none(),
                "spawn token file must exist"
            );
            let token = "test-only-run-token".to_string();
            store
                .set_run_token_hash(run, &Sha256::digest(token.as_bytes()))
                .unwrap();
            token
        });
    c.call(
        "hello",
        json!({"client": "subagent-test", "cwd": "/", "run_id": run, "run_token": token}),
    )
    .await
    .unwrap()
}
