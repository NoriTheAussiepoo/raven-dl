//! Run the downloads the settings describe.

use std::sync::Arc;

use anyhow::Context as _;
use serde_json::{Map, Value};

use raven_dl::template::{self, Sanitize};
use raven_dl::utils::format_duration;
use raven_dl::{Extracted, MediaInfo, PrintWhen, Raven, Selection};

use crate::console::{Console, format_table};
use crate::settings::Settings;

/// Read URLs from a batch file (`-` = standard input), skipping comments.
fn read_batch(path: &str) -> anyhow::Result<Vec<String>> {
    let text = if path == "-" {
        std::io::read_to_string(std::io::stdin()).context("reading URLs from standard input")?
    } else {
        std::fs::read_to_string(path).with_context(|| format!("reading batch file {path}"))?
    };
    Ok(text
        .lines()
        .map(|l| l.trim().trim_start_matches('\u{feff}'))
        .filter(|l| !l.is_empty() && !l.starts_with(['#', ';', ']']))
        .map(str::to_owned)
        .collect())
}

/// yt-dlp's shorthand for `--print`: a bare field list becomes `%(field)s`,
/// `field=` prints `field = value`.
fn expand_print(tmpl: &str) -> String {
    let field_list = regex::Regex::new(r"^(?:[\w.:,]|-\d)+=?$").expect("valid regex");
    if !field_list.is_match(tmpl) {
        return tmpl.to_owned();
    }
    match tmpl.strip_suffix('=') {
        Some(f) => format!("{f} = %({f})r"),
        None => format!("%({tmpl})s"),
    }
}

struct Runner {
    raven: Raven,
    console: Arc<Console>,
    print_json: bool,
    errors: usize,
}

impl Runner {
    fn fields(
        &self,
        info: &MediaInfo,
        sel: Option<&Selection>,
        filepath: Option<&std::path::Path>,
    ) -> Map<String, Value> {
        let mut f = self.raven.template_fields(info, sel);
        if let Some(d) = info.duration {
            f.insert("duration_string".into(), Value::String(format_duration(d)));
        }
        if let Some(sel) = sel {
            f.insert(
                "urls".into(),
                Value::String(sel.formats.iter().map(|x| x.url.clone()).collect::<Vec<_>>().join("\n")),
            );
            if let Ok(p) = self.raven.prepare_filename(info, Some(sel)) {
                f.insert("filename".into(), Value::String(p.display().to_string()));
                f.entry("filepath").or_insert(Value::String(p.display().to_string()));
            }
        }
        if let Some(p) = filepath {
            f.insert("filepath".into(), Value::String(p.display().to_string()));
            f.insert("filename".into(), Value::String(p.display().to_string()));
        }
        f.insert("formats_table".into(), Value::String(format_table(info)));
        f
    }

    fn print_templates(&self, when: PrintWhen, fields: &Map<String, Value>) {
        for (w, tmpl) in &self.raven.options().print {
            if *w != when {
                continue;
            }
            match template::render(&expand_print(tmpl), fields, Sanitize { enabled: false, restricted: false }) {
                Ok(s) => self.console.out(&s),
                Err(e) => self.console.error(&format!("--print {tmpl}: {e}")),
            }
        }
    }

    /// Prepare one item: sort, list or print, then download it unless simulating.
    async fn media(&mut self, mut info: MediaInfo) -> anyhow::Result<Option<Value>> {
        let o = self.raven.options().clone();
        self.raven.sort_formats(&mut info)?;
        if o.list_formats {
            self.console.out(&format!("[info] Available formats for {}:", info.id));
            self.console.out(&format_table(&info));
            return Ok(None);
        }
        let selections = self.raven.select_formats(&info)?;
        let first = selections.first();
        let fields = self.fields(&info, first, None);
        self.print_templates(PrintWhen::Video, &fields);
        let json = self.raven.info_json(&info, first);
        if o.dump_json {
            self.console.out(&serde_json::to_string(&json)?);
        }
        if o.simulate {
            return Ok(Some(json));
        }
        let outcome = self.raven.process_media(info.clone()).await?;
        if self.print_json {
            self.console.out(&serde_json::to_string(&json)?);
        }
        if outcome.filepath.is_some() || outcome.skipped {
            let fields = self.fields(&info, first, outcome.filepath.as_deref());
            self.print_templates(PrintWhen::AfterMove, &fields);
        }
        Ok(Some(json))
    }

    /// Handle one extraction result; returns its JSON (for -J).
    async fn extracted(&mut self, e: Extracted) -> anyhow::Result<Option<Value>> {
        match e {
            Extracted::Media(m) => self.media(*m).await,
            Extracted::Playlist(pl) => {
                let n = pl.entries.len();
                let wanted = raven_dl::parse_playlist_items(self.raven.options().playlist_items.as_deref(), n)?;
                let title = pl.title.clone().unwrap_or_else(|| pl.id.clone());
                self.console.info_line(&format!("[download] Downloading playlist: {title}"));
                self.console.info_line(&format!(
                    "[{}] Playlist {title}: Downloading {} items of {n}",
                    pl.extractor,
                    wanted.len()
                ));
                let mut entries = Vec::new();
                for (i, entry) in pl.entries.iter().cloned().enumerate() {
                    if !wanted.contains(&(i + 1)) {
                        continue;
                    }
                    self.console.info_line(&format!("[download] Downloading item {} of {}", i + 1, n));
                    match Box::pin(self.extracted(entry)).await {
                        Ok(Some(j)) => entries.push(j),
                        Ok(None) => {}
                        Err(err) if self.raven.options().ignore_errors => {
                            self.console.error(&format!("{err:#}"));
                            self.errors += 1;
                        }
                        Err(err) => return Err(err),
                    }
                    if self.raven.max_downloads_reached() {
                        break;
                    }
                }
                self.console.info_line(&format!("[download] Finished downloading playlist: {title}"));
                let mut v = serde_json::to_value(&pl)?;
                v["_type"] = Value::String("playlist".into());
                v["entries"] = Value::Array(entries);
                Ok(Some(v))
            }
            Extracted::Url { url } => {
                let e = self.raven.extract(&url).await?;
                Box::pin(self.extracted(e)).await
            }
        }
    }
}

impl Console {
    fn info_line(&self, msg: &str) {
        raven_dl::Reporter::info(self, msg);
    }
}

pub async fn run(settings: Settings) -> anyhow::Result<u8> {
    let Settings { opts, mut urls, batch_file, quiet, no_warnings, no_progress, newline, print_json, warnings } =
        settings;
    let console = Arc::new(Console::new(quiet, no_warnings, opts.verbose, newline, no_progress));
    for w in &warnings {
        raven_dl::Reporter::warning(console.as_ref(), w);
    }
    if let Some(b) = &batch_file {
        let mut batch = read_batch(b)?;
        batch.append(&mut urls);
        urls = batch;
    }
    if urls.is_empty() {
        anyhow::bail!("You must provide at least one URL.\nType raven --help to see a list of all options.");
    }
    let verbose = opts.verbose;
    let dump_single = opts.dump_single_json;
    let ignore_errors = opts.ignore_errors;
    let raven = Raven::new(opts, console.clone())?;
    if verbose {
        let ff = match raven.ffmpeg() {
            Some(f) => f.version().await.unwrap_or_else(|| f.path.display().to_string()),
            None => "not found".into(),
        };
        raven_dl::Reporter::debug(
            console.as_ref(),
            &format!("raven {} on {} {}; ffmpeg {ff}", raven_dl::VERSION, std::env::consts::OS, std::env::consts::ARCH),
        );
    }
    let mut runner = Runner { raven, console: console.clone(), print_json, errors: 0 };
    for url in urls {
        if runner.raven.max_downloads_reached() {
            raven_dl::Reporter::info(console.as_ref(), "[info] Maximum number of downloads reached, stopping");
            break;
        }
        let result = async {
            let e = runner.raven.extract(&url).await?;
            runner.extracted(e).await
        }
        .await;
        match result {
            Ok(json) => {
                if dump_single {
                    if let Some(j) = json {
                        console.out(&serde_json::to_string(&j)?);
                    }
                }
            }
            Err(e) => {
                console.error(&format!("{e:#}"));
                runner.errors += 1;
                if !ignore_errors {
                    break;
                }
            }
        }
    }
    Ok(if runner.errors > 0 { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_shorthand() {
        assert_eq!(expand_print("title"), "%(title)s");
        assert_eq!(expand_print("id,title"), "%(id,title)s");
        assert_eq!(expand_print("title="), "title = %(title)r");
        assert_eq!(expand_print("%(title)s [%(id)s]"), "%(title)s [%(id)s]");
    }
}
