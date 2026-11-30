use crate::config::ConfigDir;
use crate::http::{request, Response};
use base64::Engine as _;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// One message the publisher handed to the MQTT link (a line of the `OPENCAP_PUBLISH_TAP` file).
/// The tap is written BEFORE the message enters the outbox, so it is a superset of what can reach a broker.
#[derive(Debug, Clone)]
pub struct TapMessage {
    pub topic: String,
    pub payload: Vec<u8>,
}

impl TapMessage {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.payload).unwrap_or(Value::Null)
    }
}

/// How to start the engine.
#[derive(Debug, Clone)]
pub struct StartOptions {
    /// Extra environment (tokens, `OPENCAP_*` switches).
    pub env: Vec<(String, String)>,
    /// How long the admin API may take to answer `/health`.
    pub timeout: Duration,
    /// An `Authorization: Bearer` token for the API calls of this handle.
    pub token: Option<String>,
}

impl Default for StartOptions {
    fn default() -> Self {
        Self { env: Vec::new(), timeout: Duration::from_secs(30), token: None }
    }
}

/// The engine binary as a child process on a [`ConfigDir`], driven through its admin API.
#[derive(Debug)]
pub struct Engine {
    bin: PathBuf,
    config: PathBuf,
    workdir: PathBuf,
    api_port: u16,
    opts: StartOptions,
    child: Option<Child>,
    runs: u32,
}

impl Engine {
    /// The binary to test: `$OPENCAP_ENGINE_BIN`, else `engine/target/{release,debug}/opencap-engine`.
    /// A crate that has the binary as its own target should pass `env!("CARGO_BIN_EXE_opencap-engine")` instead.
    pub fn binary_from_env() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("OPENCAP_ENGINE_BIN") {
            return Some(PathBuf::from(p));
        }
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        ["release", "debug"]
            .iter()
            .map(|p| target.join(p).join(if cfg!(windows) { "opencap-engine.exe" } else { "opencap-engine" }))
            .find(|p| p.exists())
    }

    /// Start the binary and wait until its admin API answers `/health`.
    pub async fn start(bin: impl AsRef<Path>, cfg: &ConfigDir) -> Result<Self, String> {
        Self::start_with(bin, cfg, StartOptions::default()).await
    }

    pub async fn start_with(bin: impl AsRef<Path>, cfg: &ConfigDir, opts: StartOptions) -> Result<Self, String> {
        let mut e = Self {
            bin: bin.as_ref().to_path_buf(),
            config: cfg.config.clone(),
            workdir: cfg.root().join("engine"),
            api_port: cfg.api_port,
            opts,
            child: None,
            runs: 0,
        };
        e.spawn().await?;
        Ok(e)
    }

    async fn spawn(&mut self) -> Result<(), String> {
        std::fs::create_dir_all(&self.workdir).map_err(|e| e.to_string())?;
        self.runs += 1;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path())
            .map_err(|e| format!("open the engine log: {e}"))?;
        let mut cmd = Command::new(&self.bin);
        cmd.arg("run")
            .arg("--config")
            .arg(&self.config)
            .current_dir(&self.workdir)
            .env("OPENCAP_PUBLISH_TAP", self.tap_path())
            .stdout(Stdio::from(log.try_clone().map_err(|e| e.to_string())?))
            .stderr(Stdio::from(log))
            .stdin(Stdio::null());
        for (k, v) in &self.opts.env {
            cmd.env(k, v);
        }
        let child = cmd.spawn().map_err(|e| format!("start {}: {e}", self.bin.display()))?;
        self.child = Some(child);
        let end = Instant::now() + self.opts.timeout;
        loop {
            if let Some(status) = self.child.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
                self.child = None;
                return Err(format!("opencap-engine exited with {status}:\n{}", self.log_tail(40)));
            }
            if matches!(self.get("/health").await, Ok(r) if r.status == 200) {
                return Ok(());
            }
            if Instant::now() > end {
                return Err(format!("opencap-engine API not up after {:?}:\n{}", self.opts.timeout, self.log_tail(40)));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn api_port(&self) -> u16 {
        self.api_port
    }

    pub fn log_path(&self) -> PathBuf {
        self.workdir.join("engine.log")
    }

    pub fn tap_path(&self) -> PathBuf {
        self.workdir.join("publish_tap.jsonl")
    }

    pub fn is_running(&mut self) -> bool {
        self.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    /// Wait until the engine's `/health/ready` is 200 (every polled device finished one cycle).
    pub async fn wait_ready(&self, timeout: Duration) -> Result<(), String> {
        let end = Instant::now() + timeout;
        loop {
            if matches!(self.get("/health/ready").await, Ok(r) if r.status == 200) {
                return Ok(());
            }
            if Instant::now() > end {
                return Err(format!("not ready after {timeout:?}:\n{}", self.log_tail(40)));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub async fn get(&self, path: &str) -> std::io::Result<Response> {
        self.request("GET", path, None).await
    }

    pub async fn request(&self, method: &str, path: &str, body: Option<&Value>) -> std::io::Result<Response> {
        let auth = self.opts.token.as_ref().map(|t| format!("Bearer {t}"));
        let mut headers: Vec<(&str, &str)> = vec![("X-Opencap-Client", "testkit")];
        if let Some(a) = &auth {
            headers.push(("Authorization", a));
        }
        let bytes = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
        request(self.api_port, method, path, &headers, bytes.as_deref()).await
    }

    /// `GET path` as JSON; panics on a transport error (the test has nothing to compare).
    pub async fn get_json(&self, path: &str) -> Value {
        self.get(path).await.unwrap_or_else(|e| panic!("GET {path}: {e}")).json()
    }

    pub async fn health(&self) -> Value {
        self.get_json("/health").await
    }

    pub async fn device_detail(&self, id: &str) -> Value {
        self.get_json(&format!("/devices/{id}")).await
    }

    pub async fn device_values(&self, id: &str) -> Value {
        self.get_json(&format!("/devices/{id}/values")).await
    }

    /// The JSON log lines whose `event` (or tracing `message`) is `event`.
    pub fn log_events(&self, event: &str) -> Vec<Value> {
        let text = std::fs::read_to_string(self.log_path()).unwrap_or_default();
        text.lines()
            .filter(|l| l.starts_with('{'))
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|r| r.get("event").or_else(|| r.get("message")).and_then(Value::as_str) == Some(event))
            .collect()
    }

    pub fn log_tail(&self, lines: usize) -> String {
        let text = std::fs::read_to_string(self.log_path()).unwrap_or_else(|_| "(no engine log)".into());
        let all: Vec<&str> = text.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }

    /// Every message the publisher has handed to the MQTT link since the first start.
    pub fn tap(&self) -> Vec<TapMessage> {
        let text = std::fs::read_to_string(self.tap_path()).unwrap_or_default();
        text.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| {
                let topic = v.get("topic")?.as_str()?.to_string();
                let b64 = v.get("payload_b64")?.as_str()?;
                let payload = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
                Some(TapMessage { topic, payload })
            })
            .collect()
    }

    /// `opencap-engine <args>` to completion: (exit code, stdout and stderr).
    pub fn cli(bin: impl AsRef<Path>, args: &[&str], cwd: Option<&Path>) -> Result<(i32, String), String> {
        let mut cmd = Command::new(bin.as_ref());
        cmd.args(args).stdin(Stdio::null());
        if let Some(c) = cwd {
            cmd.current_dir(c);
        }
        let out = cmd.output().map_err(|e| format!("run {}: {e}", bin.as_ref().display()))?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        Ok((out.status.code().unwrap_or(-1), text))
    }

    /// Stop with SIGTERM (a clean shutdown, exit 0); kills it and fails when it takes longer than `timeout`.
    /// Windows has no SIGTERM: there the process is terminated and its exit code is not 0.
    pub async fn stop(&mut self, timeout: Duration) -> Result<ExitStatus, String> {
        let Some(mut child) = self.child.take() else {
            return Err("the engine is not running".into());
        };
        terminate(&mut child);
        let end = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                return Ok(status);
            }
            if Instant::now() > end {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("opencap-engine did not stop within {timeout:?}:\n{}", self.log_tail(40)));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Kill without a chance to clean up (a crash, a power cut).
    pub fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Stop and start again on the same config, log and tap (they keep growing); waits for the API.
    pub async fn restart(&mut self) -> Result<(), String> {
        if self.child.is_some() {
            self.stop(Duration::from_secs(15)).await?;
        }
        self.spawn().await
    }

    /// How many times this handle has started the process.
    pub fn starts(&self) -> u32 {
        self.runs
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(unix)]
fn terminate(child: &mut Child) {
    let ok = Command::new("kill").arg("-TERM").arg(child.id().to_string()).status().is_ok_and(|s| s.success());
    if !ok {
        let _ = child.kill();
    }
}

#[cfg(not(unix))]
fn terminate(child: &mut Child) {
    let _ = child.kill();
}

impl Engine {
    /// [`Engine::cli`] without blocking the runtime: the test's simulators keep running while the
    /// binary does its read.
    pub async fn run_cli(bin: impl AsRef<Path>, args: &[&str]) -> Result<(i32, String), String> {
        let bin = bin.as_ref().to_path_buf();
        let args: Vec<String> = args.iter().map(|a| (*a).to_string()).collect();
        tokio::task::spawn_blocking(move || {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            Engine::cli(&bin, &refs, None)
        })
        .await
        .map_err(|e| e.to_string())?
    }
}
