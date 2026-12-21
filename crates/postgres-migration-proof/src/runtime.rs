use crate::{RuntimeArgs, check_interrupt};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Responses {
    inflight: HashMap<u64, Sender<Value>>,
    closed: bool,
}

pub struct Runtime {
    child: Child,
    input: Mutex<Option<ChildStdin>>,
    pending: Arc<Mutex<Responses>>,
    next: AtomicU64,
}

impl Runtime {
    pub fn start(args: &RuntimeArgs, admin_url: Option<&str>) -> Result<Self> {
        let mut command = Command::new(&args.runtime);
        command.args(&args.runtime_arg);
        if let Some(url) = admin_url {
            command.env("TEST_ADMIN_DATABASE_URL", url);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .with_context(|| format!("Starting {}", args.runtime.display()))?;
        let input = Mutex::new(child.stdin.take());
        let output = child.stdout.take().context("Missing runtime stdout")?;
        let pending = Arc::new(Mutex::new(Responses::default()));
        let responses = pending.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let response = line
                    .ok()
                    .and_then(|line| serde_json::from_str::<Value>(&line).ok());
                let Some(response) = response else { break };
                let Some(id) = response.get("id").and_then(Value::as_u64) else {
                    break;
                };
                if let Some(sender) = responses.lock().unwrap().inflight.remove(&id) {
                    let _ = sender.send(response);
                }
            }
            let mut pending = responses.lock().unwrap();
            pending.closed = true;
            pending.inflight.clear();
        });
        Ok(Self {
            child,
            input,
            pending,
            next: AtomicU64::new(1),
        })
    }

    pub fn call<T: DeserializeOwned>(&self, operation: &str, args: Value) -> Result<T> {
        self.call_before(
            operation,
            args,
            Instant::now() + Duration::from_secs(55 * 60),
        )
    }

    pub fn call_before<T: DeserializeOwned>(
        &self,
        operation: &str,
        args: Value,
        deadline: Instant,
    ) -> Result<T> {
        check_interrupt()?;
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (send, receive) = mpsc::channel();
        {
            let mut pending = self.pending.lock().unwrap();
            ensure!(
                !pending.closed,
                "Migration runtime closed its response stream"
            );
            pending.inflight.insert(id, send);
        }
        let result = (|| {
            let request = json!({ "id": id, "operation": operation, "args": args });
            {
                let mut input = self.input.lock().unwrap();
                let input = input.as_mut().context("Migration runtime closed")?;
                writeln!(input, "{request}").context("Sending migration request")?;
            }
            loop {
                check_interrupt()?;
                let remaining = deadline.saturating_duration_since(Instant::now());
                ensure!(!remaining.is_zero(), "Migration runtime timed out");
                match receive.recv_timeout(remaining.min(Duration::from_millis(100))) {
                    Ok(response) => {
                        if let Some(error) = response["error"].as_str() {
                            bail!("{error}");
                        }
                        let value = response.get("value").context("Invalid runtime response")?;
                        return serde_json::from_value(value.clone())
                            .context("Invalid runtime result");
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(anyhow!("Migration runtime closed its response stream"));
                    }
                }
            }
        })();
        self.pending.lock().unwrap().inflight.remove(&id);
        result.with_context(|| format!("{operation} failed"))
    }

    pub fn cancel(&self) {
        self.input.lock().unwrap().take();
    }

    pub fn finish(mut self) -> Result<()> {
        self.input.get_mut().unwrap().take();
        let status = self.child.wait().context("Waiting for migration runtime")?;
        ensure!(status.success(), "Migration runtime exited with {status}");
        Ok(())
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.input.get_mut().unwrap().take();
        let deadline = Instant::now() + Duration::from_secs(10);
        while matches!(self.child.try_wait(), Ok(None)) {
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

pub fn clone_database(
    runtime: &Runtime,
    database: &str,
    template: &str,
    deadline: Instant,
) -> Result<()> {
    runtime.call_before(
        "clone",
        json!({ "database": database, "template": template }),
        deadline,
    )
}
