//! Solving YouTube's JavaScript "n" and signature challenges.
//!
//! Raven runs yt-dlp's EJS solver scripts (vendored in `assets/ejs`, Unlicense)
//! in a JavaScript runtime. Runtimes are tried in this order unless the user
//! says otherwise: **deno**, then **node**, then the **built-in QuickJS**.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::error::{Error, Result};

/// Version of the vendored yt-dlp/ejs scripts.
pub const EJS_VERSION: &str = "0.9.0";
const LIB_SCRIPT: &str = include_str!("../assets/ejs/yt.solver.lib.min.js");
const CORE_SCRIPT: &str = include_str!("../assets/ejs/yt.solver.core.js");

/// SHA3-512 hashes published by yt-dlp for EJS 0.9.0.
const LIB_SHA3: &str = "598d95a352b2dbdd2717ae55345ecb3518a1477dcec6793146871981c499bafe2febc192374db02084c9be17b6f79be63d77ce5bf891ea05a621b7f4c8a7fbbb";
const CORE_SHA3: &str = "740a88b77021cba4cedc1f165bed01975a6a4697708aca26f1e53ccb4a109b5880411d519947545e36fde2c44e8d038c2d301168786aadedbfc95b63d1471320";

const MIN_DENO: (u64, u64, u64) = (2, 3, 0);
const MIN_NODE: (u64, u64, u64) = (22, 0, 0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeKind {
    Deno,
    Node,
    /// QuickJS compiled into Raven (cargo feature `quickjs`).
    BuiltinQuickJs,
}

impl RuntimeKind {
    pub fn name(self) -> &'static str {
        match self {
            RuntimeKind::Deno => "deno",
            RuntimeKind::Node => "node",
            RuntimeKind::BuiltinQuickJs => "quickjs (built-in)",
        }
    }
}

/// What the user asked for.
#[derive(Debug, Clone, Default)]
pub enum RuntimeChoice {
    /// deno → node → built-in QuickJS.
    #[default]
    Auto,
    /// Skip the search for deno/node and use the built-in QuickJS.
    BuiltinOnly,
    /// Only these runtimes, in this order (optionally with explicit paths).
    List(Vec<(RuntimeKind, Option<PathBuf>)>),
    /// Do not solve challenges at all.
    Disabled,
}

impl RuntimeChoice {
    /// Parse `deno`, `node:/path/to/node`, `quickjs`, `auto`, `none` (comma separated).
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        match s.to_ascii_lowercase().as_str() {
            "" | "auto" | "default" => return Ok(Self::Auto),
            "none" | "off" => return Ok(Self::Disabled),
            "quickjs" | "builtin" | "built-in" => return Ok(Self::BuiltinOnly),
            _ => {}
        }
        let mut list = Vec::new();
        for item in s.split(',').map(str::trim).filter(|i| !i.is_empty()) {
            let (name, path) = match item.split_once(':') {
                // Keep Windows drive letters (C:\...) attached to the path.
                Some((n, p)) if !n.is_empty() && n.len() > 1 => (n, Some(PathBuf::from(p))),
                _ => (item, None),
            };
            let kind = match name.to_ascii_lowercase().as_str() {
                "deno" => RuntimeKind::Deno,
                "node" | "nodejs" => RuntimeKind::Node,
                "quickjs" | "builtin" | "built-in" => RuntimeKind::BuiltinQuickJs,
                other => {
                    return Err(Error::InvalidInput(format!(
                        "unknown JavaScript runtime \"{other}\" (use deno, node or quickjs)"
                    )));
                }
            };
            list.push((kind, path));
        }
        Ok(Self::List(list))
    }
}

/// A runtime that was found and can be used.
#[derive(Debug, Clone)]
pub struct JsRuntime {
    pub kind: RuntimeKind,
    pub path: Option<PathBuf>,
    pub version: String,
}

impl std::fmt::Display for JsRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.kind.name(), self.version)?;
        if let Some(p) = &self.path {
            write!(f, " ({})", p.display())?;
        }
        Ok(())
    }
}

fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let re = regex::Regex::new(r"(\d+)\.(\d+)\.(\d+)").ok()?;
    let c = re.captures(text)?;
    Some((c[1].parse().ok()?, c[2].parse().ok()?, c[3].parse().ok()?))
}

async fn probe(kind: RuntimeKind, path: Option<PathBuf>) -> std::result::Result<JsRuntime, String> {
    if kind == RuntimeKind::BuiltinQuickJs {
        return if cfg!(feature = "quickjs") {
            Ok(JsRuntime { kind, path: None, version: "quickjs-ng (rquickjs)".into() })
        } else {
            Err("this build of Raven has no built-in QuickJS (cargo feature `quickjs`)".into())
        };
    }
    let exe = match path {
        Some(p) => p,
        None => crate::utils::which(kind.name()).ok_or_else(|| format!("{} not found on PATH", kind.name()))?,
    };
    let out = Command::new(&exe)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let version = parse_version(&text).ok_or_else(|| format!("cannot read {} version", kind.name()))?;
    let min = if kind == RuntimeKind::Deno { MIN_DENO } else { MIN_NODE };
    if version < min {
        return Err(format!(
            "{} {}.{}.{} is too old (need {}.{}.{} or newer)",
            kind.name(),
            version.0,
            version.1,
            version.2,
            min.0,
            min.1,
            min.2
        ));
    }
    Ok(JsRuntime { kind, path: Some(exe), version: format!("{}.{}.{}", version.0, version.1, version.2) })
}

/// Find the runtime to use. Returns the runtime and notes about skipped candidates.
pub async fn detect(choice: &RuntimeChoice) -> (Option<JsRuntime>, Vec<String>) {
    let candidates: Vec<(RuntimeKind, Option<PathBuf>)> = match choice {
        RuntimeChoice::Disabled => return (None, vec!["JavaScript challenge solving is disabled".into()]),
        RuntimeChoice::Auto => {
            vec![(RuntimeKind::Deno, None), (RuntimeKind::Node, None), (RuntimeKind::BuiltinQuickJs, None)]
        }
        RuntimeChoice::BuiltinOnly => vec![(RuntimeKind::BuiltinQuickJs, None)],
        RuntimeChoice::List(l) => l.clone(),
    };
    let mut notes = Vec::new();
    for (kind, path) in candidates {
        match probe(kind, path).await {
            Ok(rt) => return (Some(rt), notes),
            Err(e) => notes.push(e),
        }
    }
    (None, notes)
}

/// Check the vendored scripts were not altered (same check yt-dlp does).
pub fn verify_scripts() -> Result<()> {
    use sha3::{Digest, Sha3_512};
    for (name, code, expected) in [("lib", LIB_SCRIPT, LIB_SHA3), ("core", CORE_SCRIPT, CORE_SHA3)] {
        let got = hex::encode(Sha3_512::digest(code.as_bytes()));
        if got != expected {
            return Err(Error::JsChallenge(format!("challenge solver {name} script hash mismatch")));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChallengeType {
    N,
    Sig,
}

impl ChallengeType {
    fn as_str(self) -> &'static str {
        match self {
            ChallengeType::N => "n",
            ChallengeType::Sig => "sig",
        }
    }
}

/// One batch of challenges of one type.
#[derive(Debug, Clone)]
pub struct ChallengeRequest {
    pub kind: ChallengeType,
    pub challenges: Vec<String>,
}

/// Solutions per request (`Err` holds the solver's error message).
pub type Solutions = Vec<std::result::Result<HashMap<String, String>, String>>;

/// The player code handed to the solver.
#[derive(Debug, Clone, Copy)]
pub enum Player<'a> {
    /// The player JS as downloaded; the solver also returns its preprocessed form.
    Raw(&'a str),
    /// Output of an earlier run (`preprocessed_player`), which skips the slow parsing step.
    Preprocessed(&'a str),
}

/// What [`solve`] returns.
#[derive(Debug, Default)]
pub struct Solved {
    pub solutions: Solutions,
    /// The preprocessed player, when the input was [`Player::Raw`]; worth caching.
    pub preprocessed: Option<String>,
}

fn build_input(player: Player<'_>, requests: &[ChallengeRequest]) -> Value {
    let reqs: Vec<Value> =
        requests.iter().map(|r| json!({"type": r.kind.as_str(), "challenges": r.challenges})).collect();
    match player {
        Player::Raw(p) => json!({"type": "player", "player": p, "requests": reqs, "output_preprocessed": true}),
        Player::Preprocessed(p) => json!({"type": "preprocessed", "preprocessed_player": p, "requests": reqs}),
    }
}

fn script_prelude() -> String {
    format!(
        "{LIB_SCRIPT}\n\
         function require(name) {{ const result = ((typeof lib !== 'undefined' && lib.lib) ? lib.lib : lib)[name]; \
         if (!result) {{ throw `Missing library: ${{name}}`; }} return result; }}\n\
         if (typeof structuredClone !== 'function') {{ var structuredClone = function(x) {{ return JSON.parse(JSON.stringify(x)); }}; }}\n\
         {CORE_SCRIPT}\n"
    )
}

/// Solve challenges for one player JS file.
pub async fn solve(rt: &JsRuntime, player: Player<'_>, requests: &[ChallengeRequest]) -> Result<Solved> {
    verify_scripts()?;
    let input = build_input(player, requests);
    let output: Value = match rt.kind {
        RuntimeKind::Deno | RuntimeKind::Node => {
            let script = format!("{}console.log(JSON.stringify(jsc.default({})));\n", script_prelude(), input);
            let stdout = run_external(rt, &script).await?;
            serde_json::from_str(stdout.trim())
                .map_err(|e| Error::JsChallenge(format!("{} returned invalid JSON: {e}", rt.kind.name())))?
        }
        RuntimeKind::BuiltinQuickJs => {
            let script = format!("{}JSON.stringify(jsc.default({}));\n", script_prelude(), input);
            let text = run_quickjs(script).await?;
            serde_json::from_str(&text)
                .map_err(|e| Error::JsChallenge(format!("QuickJS returned invalid JSON: {e}")))?
        }
    };
    if output["type"] == "error" {
        return Err(Error::JsChallenge(format!(
            "challenge solver failed: {}",
            output["error"].as_str().unwrap_or("unknown error")
        )));
    }
    let responses = output["responses"].as_array().cloned().unwrap_or_default();
    if responses.len() != requests.len() {
        return Err(Error::JsChallenge("challenge solver returned the wrong number of responses".into()));
    }
    let preprocessed = output["preprocessed_player"].as_str().map(str::to_owned);
    let solutions = responses
        .into_iter()
        .map(|r| {
            if r["type"] == "error" {
                Err(r["error"].as_str().unwrap_or("unknown error").to_owned())
            } else {
                Ok(r["data"]
                    .as_object()
                    .map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned()))).collect())
                    .unwrap_or_default())
            }
        })
        .collect();
    Ok(Solved { solutions, preprocessed })
}

async fn run_external(rt: &JsRuntime, script: &str) -> Result<String> {
    let exe = rt.path.clone().ok_or_else(|| Error::JsChallenge("runtime path missing".into()))?;
    let mut cmd = Command::new(&exe);
    match rt.kind {
        RuntimeKind::Deno => {
            // Same sandboxing flags as yt-dlp: no network, no npm, no config, no prompts.
            cmd.args([
                "run",
                "--ext=js",
                "--no-code-cache",
                "--no-prompt",
                "--no-remote",
                "--no-lock",
                "--node-modules-dir=none",
                "--no-config",
                "--no-npm",
                "--cached-only",
                "-",
            ]);
        }
        RuntimeKind::Node => {
            let v = parse_version(&rt.version).unwrap_or((0, 0, 0));
            if v < (23, 5, 0) {
                cmd.args(["--experimental-permission", "--no-warnings=ExperimentalWarning"]);
            } else {
                cmd.arg("--permission");
            }
            cmd.arg("-");
        }
        RuntimeKind::BuiltinQuickJs => unreachable!(),
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| Error::JsChallenge(format!("cannot start {}: {e}", exe.display())))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let script = script.to_owned();
    let writer = tokio::spawn(async move {
        let r = stdin.write_all(script.as_bytes()).await;
        drop(stdin);
        r
    });
    let out = tokio::time::timeout(std::time::Duration::from_secs(120), child.wait_with_output())
        .await
        .map_err(|_| Error::JsChallenge(format!("{} timed out solving challenges", rt.kind.name())))??;
    let _ = writer.await;
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stderr: Vec<&str> = stderr
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with("Download ") && !l.starts_with("[stdin]:"))
        .collect();
    if !out.status.success() {
        return Err(Error::JsChallenge(format!(
            "error running {} (exit {}): {}",
            rt.kind.name(),
            out.status,
            stderr.join(" | ")
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(feature = "quickjs")]
async fn run_quickjs(script: String) -> Result<String> {
    // meriyah recurses deeply while parsing the player, so use a big dedicated stack.
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("raven-quickjs".into())
        .stack_size(256 * 1024 * 1024)
        .spawn(move || {
            let result = (|| -> std::result::Result<String, String> {
                let rt = rquickjs::Runtime::new().map_err(|e| e.to_string())?;
                rt.set_max_stack_size(240 * 1024 * 1024);
                let ctx = rquickjs::Context::full(&rt).map_err(|e| e.to_string())?;
                ctx.with(|ctx| {
                    ctx.eval::<String, _>(script).map_err(|e| {
                        if let rquickjs::Error::Exception = e {
                            let ex = ctx.catch();
                            if let Some(ex) = ex.as_exception() {
                                return ex.message().unwrap_or_default().to_string();
                            }
                            return format!("{ex:?}");
                        }
                        e.to_string()
                    })
                })
            })();
            let _ = tx.send(result);
        })
        .map_err(|e| Error::JsChallenge(format!("cannot start QuickJS thread: {e}")))?;
    rx.await
        .map_err(|_| Error::JsChallenge("QuickJS thread crashed".into()))?
        .map_err(|e| Error::JsChallenge(format!("QuickJS error: {e}")))
}

#[cfg(not(feature = "quickjs"))]
async fn run_quickjs(_script: String) -> Result<String> {
    Err(Error::JsChallenge("this build of Raven has no built-in QuickJS".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_match_published_hashes() {
        verify_scripts().unwrap();
    }

    #[test]
    fn parse_choice() {
        assert!(matches!(RuntimeChoice::parse("auto").unwrap(), RuntimeChoice::Auto));
        assert!(matches!(RuntimeChoice::parse("quickjs").unwrap(), RuntimeChoice::BuiltinOnly));
        match RuntimeChoice::parse("node:C:\\tools\\node.exe,deno").unwrap() {
            RuntimeChoice::List(l) => {
                assert_eq!(l[0].0, RuntimeKind::Node);
                assert_eq!(l[0].1.as_deref(), Some(std::path::Path::new("C:\\tools\\node.exe")));
                assert_eq!(l[1].0, RuntimeKind::Deno);
            }
            _ => panic!(),
        }
    }
}
