//! What both command-line modes produce: library options plus CLI-only behaviour.

use raven_dl::Options;
use raven_dl::jsc::{RuntimeChoice, RuntimeKind};

#[derive(Debug, Default)]
pub struct Settings {
    pub opts: Options,
    pub urls: Vec<String>,
    /// `-a FILE` (`-` reads standard input).
    pub batch_file: Option<String>,
    pub quiet: bool,
    pub no_warnings: bool,
    pub no_progress: bool,
    pub newline: bool,
    /// `--print-json`: print the info JSON and still download.
    pub print_json: bool,
    /// Messages to show once the reporter exists (unsupported yt-dlp options, ...).
    pub warnings: Vec<String>,
}

/// The leading flags that may come before `--yt-dlp`.
#[derive(Debug, Default, Clone)]
pub struct GlobalFlags {
    pub builtin_js: bool,
    pub js_runtime: Vec<String>,
}

impl GlobalFlags {
    /// The runtime choice these flags ask for, if any.
    pub fn runtime_choice(&self) -> anyhow::Result<Option<RuntimeChoice>> {
        if self.builtin_js {
            return Ok(Some(RuntimeChoice::BuiltinOnly));
        }
        if self.js_runtime.is_empty() {
            return Ok(None);
        }
        let mut list: Vec<(RuntimeKind, Option<std::path::PathBuf>)> = Vec::new();
        for spec in &self.js_runtime {
            match RuntimeChoice::parse(spec)? {
                RuntimeChoice::List(mut l) => list.append(&mut l),
                RuntimeChoice::BuiltinOnly => list.push((RuntimeKind::BuiltinQuickJs, None)),
                other if self.js_runtime.len() == 1 => return Ok(Some(other)),
                _ => anyhow::bail!("--js-runtime auto/none cannot be combined with other runtimes"),
            }
        }
        Ok(Some(RuntimeChoice::List(list)))
    }
}

/// How the command line asks Raven to read the rest of it.
#[derive(Debug)]
pub enum Mode {
    Native(Vec<String>),
    YtDlp { globals: GlobalFlags, args: Vec<String> },
}

pub const GLOBAL_FLAGS_HINT: &str = "only --builtin-js and --js-runtime may come before --yt-dlp";

/// Split `argv` (without the program name) into the mode and its arguments.
///
/// `--yt-dlp` switches to yt-dlp-compatible parsing for everything after it.
/// Only the global flags `--builtin-js` and `--js-runtime NAME[:PATH]` may
/// come before it.
pub fn split_mode(args: Vec<String>) -> anyhow::Result<Mode> {
    let mut globals = GlobalFlags::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--builtin-js" => globals.builtin_js = true,
            "--js-runtime" => {
                let v = args.get(i + 1).ok_or_else(|| anyhow::anyhow!("--js-runtime needs a value: NAME[:PATH]"))?;
                globals.js_runtime.push(v.clone());
                i += 1;
            }
            _ if a.starts_with("--js-runtime=") => globals.js_runtime.push(a["--js-runtime=".len()..].to_owned()),
            "--yt-dlp" => {
                let rest = args[i + 1..].to_vec();
                for (j, r) in rest.iter().enumerate() {
                    if r == "--" {
                        break;
                    }
                    if r == "--builtin-js" || r == "--js-runtime" || r.starts_with("--js-runtime=") {
                        // `--js-runtimes` (plural) is yt-dlp's own option and is fine here.
                        anyhow::bail!(
                            "{} must come before --yt-dlp (found it as argument {} after it)",
                            r.split('=').next().unwrap_or(r),
                            j + 1
                        );
                    }
                }
                return Ok(Mode::YtDlp { globals, args: rest });
            }
            _ => break,
        }
        i += 1;
    }
    // Native mode: a later --yt-dlp is a mistake, not a URL.
    for a in &args[i..] {
        if a == "--" {
            break;
        }
        if a == "--yt-dlp" {
            anyhow::bail!("--yt-dlp must be the first option ({GLOBAL_FLAGS_HINT})");
        }
    }
    Ok(Mode::Native(args))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn modes() {
        match split_mode(v("--builtin-js --yt-dlp -f best URL")).unwrap() {
            Mode::YtDlp { globals, args } => {
                assert!(globals.builtin_js);
                assert_eq!(args, v("-f best URL"));
            }
            m => panic!("{m:?}"),
        }
        match split_mode(v("--js-runtime node:/usr/bin/node --yt-dlp URL")).unwrap() {
            Mode::YtDlp { globals, .. } => assert_eq!(globals.js_runtime, ["node:/usr/bin/node"]),
            m => panic!("{m:?}"),
        }
        assert!(matches!(split_mode(v("-f best URL")).unwrap(), Mode::Native(_)));
        assert!(matches!(split_mode(v("--builtin-js URL")).unwrap(), Mode::Native(_)));
        assert!(split_mode(v("-f best --yt-dlp URL")).is_err());
        assert!(split_mode(v("--yt-dlp -f best --builtin-js URL")).is_err());
        assert!(matches!(split_mode(v("--yt-dlp --js-runtimes node URL")).unwrap(), Mode::YtDlp { .. }));
        assert!(matches!(split_mode(v("URL -- --yt-dlp")).unwrap(), Mode::Native(_)));
    }
}
