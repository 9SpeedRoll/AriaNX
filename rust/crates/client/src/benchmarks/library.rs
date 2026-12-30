//! The saved runs in one folder. Raw exports are only ever read or deleted.
//! Names and tags live in a separate file beside them.
use super::results::{self, Frames, SingleReport};
use artemis_overlay::{ResultKind, ResultPage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
};

const INDEX: &str = "library.json";
const VERSION: u32 = 1;
pub(crate) const NAME_CHARS: usize = 48;
const TAG_CHARS: usize = 16;
const TAGS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Benchmark,
    Pacing,
}

/// The file name without its extension. Diagnostics, staging folders and
/// everything else in the folder never become an Id, so they are never shown
/// or deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Id {
    pub kind: Kind,
    pub stamp: u64,
}

impl Id {
    fn parse(stem: &str) -> Option<Self> {
        let (kind, digits) = if let Some(digits) = stem.strip_prefix("benchmark_") {
            (Kind::Benchmark, digits)
        } else {
            (Kind::Pacing, stem.strip_prefix("pacing_")?)
        };
        let id = Self {
            kind,
            stamp: digits.parse().ok()?,
        };
        // "+5" and "05" would address a different file than the one listed.
        (id.stem() == stem).then_some(id)
    }

    pub fn stem(self) -> String {
        match self.kind {
            Kind::Benchmark => format!("benchmark_{}", self.stamp),
            Kind::Pacing => format!("pacing_{}", self.stamp),
        }
    }

    pub fn seconds(self) -> u64 {
        match self.kind {
            Kind::Benchmark => self.stamp,
            Kind::Pacing => self.stamp / 1000,
        }
    }

    fn file(self, dir: &Path, extension: &str) -> PathBuf {
        dir.join(format!("{}.{extension}", self.stem()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Label {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Metadata {
    version: u32,
    runs: BTreeMap<String, Label>,
}

impl Default for Metadata {
    fn default() -> Self {
        Self {
            version: VERSION,
            runs: BTreeMap::new(),
        }
    }
}

impl Metadata {
    /// InvalidData means the file is damaged. Unsupported means a newer
    /// version wrote it.
    pub fn load(dir: &Path) -> io::Result<Self> {
        let Some(file) = artemis_settings::open_saved(&dir.join(INDEX))? else {
            return Ok(Self::default());
        };
        let mut bytes = Vec::new();
        file.take(4 << 20).read_to_end(&mut bytes)?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
        if value["version"]
            .as_u64()
            .is_some_and(|v| v > VERSION.into())
        {
            return Err(ErrorKind::Unsupported.into());
        }
        serde_json::from_value(value).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
    }

    pub fn name(&self, stem: &str) -> Option<&str> {
        self.runs
            .get(stem)
            .map(|l| l.name.as_str())
            .filter(|n| !n.is_empty())
    }
}

/// Change one label. A damaged index is set aside first, never overwritten.
pub(crate) fn label(dir: &Path, id: Id, label: Label) -> io::Result<()> {
    let mut all = match Metadata::load(dir) {
        Err(e) if e.kind() == ErrorKind::InvalidData => {
            let spare = (1..100)
                .map(|n| dir.join(format!("library-damaged-{n}.json")))
                .find(|p| !p.exists())
                .ok_or(ErrorKind::AlreadyExists)?;
            fs::rename(dir.join(INDEX), spare)?;
            Metadata::default()
        }
        other => other?,
    };
    if label == Label::default() {
        if all.runs.remove(&id.stem()).is_none() {
            return Ok(());
        }
    } else {
        all.runs.insert(id.stem(), label);
    }
    artemis_settings::replace_file(&dir.join(INDEX), &serde_json::to_vec_pretty(&all)?)
}

/// One line of printable text with single spaces.
fn clean(text: &str, limit: usize) -> String {
    let words: Vec<_> = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect();
    let text: String = words.join(" ").chars().take(limit).collect();
    text.trim_end().to_owned()
}

pub(crate) fn name(text: &str) -> String {
    clean(text, NAME_CHARS)
}

/// Comma separated, without repeats that differ only in case.
pub(crate) fn tags(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tag in text.split(',').map(|t| clean(t, TAG_CHARS)) {
        if !tag.is_empty()
            && out.len() < TAGS
            && !out.iter().any(|t| t.to_lowercase() == tag.to_lowercase())
        {
            out.push(tag);
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub id: Id,
    /// Sizes in bytes. None is a missing file.
    pub json: Option<u64>,
    pub csv: Option<u64>,
    pub app: String,
    /// Resolution, frame rate and length, when the summary could be read.
    pub detail: String,
    pub label: Label,
}

impl Entry {
    /// A problem visible without opening the full recording.
    pub fn problem(&self) -> Option<&'static str> {
        match (self.id.kind, self.json, self.csv) {
            (_, Some(0), None | Some(0)) | (_, None, Some(0)) => Some("Empty file"),
            (Kind::Benchmark, None | Some(0), _) => Some("Summary only"),
            _ => None,
        }
    }
}

/// Newest first. `index` reports names that could not be read.
pub(crate) struct Listing {
    pub runs: Vec<Entry>,
    pub index: io::Result<()>,
}

pub(crate) fn list(dir: &Path) -> io::Result<Listing> {
    let files = match fs::read_dir(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(Listing {
                runs: Vec::new(),
                index: Ok(()),
            })
        }
        other => other?,
    };
    let (mut names, index) = match Metadata::load(dir) {
        Ok(all) => (all, Ok(())),
        Err(e) => (Metadata::default(), Err(e)),
    };
    let mut found = BTreeMap::<String, Entry>::new();
    for file in files {
        let file = file?;
        let path = file.file_name();
        let Some((stem, extension)) = path.to_str().and_then(|n| n.rsplit_once('.')) else {
            continue;
        };
        let Some(id) = Id::parse(stem) else { continue };
        // Pacing comparisons have never written a CSV file.
        let json = extension == "json";
        if !json && (extension != "csv" || id.kind == Kind::Pacing) {
            continue;
        }
        let meta = file.metadata()?;
        if !meta.is_file() {
            continue;
        }
        let entry = found.entry(stem.to_owned()).or_insert_with(|| Entry {
            id,
            json: None,
            csv: None,
            app: String::new(),
            detail: String::new(),
            label: names.runs.remove(stem).unwrap_or_default(),
        });
        *(if json {
            &mut entry.json
        } else {
            &mut entry.csv
        }) = Some(meta.len());
    }
    let mut runs: Vec<_> = found.into_values().collect();
    for run in &mut runs {
        if run.id.kind == Kind::Pacing {
            run.detail = "4 modes".into();
        } else if let Ok(report) = summary(&run.id.file(dir, "csv")) {
            let p = &report.profile;
            run.app = clean(report.stats["app"].as_str().unwrap_or(""), 40);
            if let (Some(w), Some(h), Some(fps), Some(s)) = (
                p["width"].as_i64(),
                p["height"].as_i64(),
                p["fps"].as_i64(),
                report.summary["duration_seconds"].as_f64(),
            ) {
                run.detail = format!("{w}×{h}  ·  {fps} FPS  ·  {s:.0} s");
            }
        }
    }
    runs.sort_by_key(|r| std::cmp::Reverse((r.id.seconds(), r.id.stamp)));
    Ok(Listing { runs, index })
}

/// The first record after the header, by column name.
fn record(text: &str) -> Option<Vec<(String, String)>> {
    let mut rows = vec![vec![String::new()]];
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let row = rows.last_mut()?;
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                row.last_mut()?.push('"');
            }
            '"' => quoted = !quoted,
            ',' if !quoted => row.push(String::new()),
            '\r' if !quoted => (),
            '\n' if !quoted => {
                if rows.len() == 2 {
                    break;
                }
                rows.push(vec![String::new()]);
            }
            c => row.last_mut()?.push(c),
        }
    }
    let [header, values] = <[_; 2]>::try_from(rows).ok()?;
    (!quoted && header.len() == values.len()).then(|| header.into_iter().zip(values).collect())
}

/// Rebuild the report from the paired CSV. It has no frames and fewer
/// distributions than the JSON file.
fn summary(path: &Path) -> io::Result<SingleReport> {
    let mut text = String::new();
    fs::File::open(path)?
        .take(256 << 10)
        .read_to_string(&mut text)?;
    let cells = record(&text).ok_or(ErrorKind::InvalidData)?;
    let mut report = SingleReport::default();
    for (key, text) in cells {
        let value = match key.as_str() {
            "codec" | "platform" | "operation_mode" | "captured_at" | "host" | "app" => {
                Value::String(text)
            }
            _ => serde_json::from_str(&text).unwrap_or(Value::Null),
        };
        if let Some((name, field)) = key.strip_prefix("stats_").and_then(|k| k.rsplit_once('_')) {
            report.stats[name][field] = value;
            continue;
        }
        // Each key belongs to one section of the JSON file. Only the reader
        // of that section looks it up, so copies in the others are harmless.
        report.profile[&key] = value.clone();
        report.summary[&key] = value.clone();
        report.runtime[&key] = value.clone();
        report.stats[&key] = value;
    }
    Ok(report)
}

/// Read the whole run. A benchmark falls back to its CSV summary.
pub(crate) fn open(dir: &Path, entry: &Entry) -> io::Result<ResultPage> {
    let id = entry.id;
    let kind = match id.kind {
        Kind::Benchmark => ResultKind::Benchmark,
        Kind::Pacing => ResultKind::Comparison,
    };
    let page = results::open(&id.file(dir, "json"), kind, id.stamp);
    let mut page = match page {
        Err(e) if id.kind == Kind::Benchmark => {
            let report = summary(&id.file(dir, "csv")).map_err(|_| e)?;
            let mut page = results::single(&report, &Frames::default(), id.stamp, kind)
                .ok_or(ErrorKind::InvalidData)?;
            page.facts.missing = Some(if entry.json.is_none() {
                "The main file is missing. These averages come from the CSV summary."
            } else {
                "The main file is damaged. These averages come from the CSV summary."
            });
            page
        }
        other => other?,
    };
    page.facts.name = (!entry.label.name.is_empty()).then(|| entry.label.name.clone());
    Ok(page)
}

/// Delete one run's files and then its label. Nothing is removed if either
/// path is not a plain file.
pub(crate) fn delete(dir: &Path, id: Id) -> io::Result<()> {
    let mut files = Vec::new();
    let extensions: &[&str] = match id.kind {
        Kind::Benchmark => &["json", "csv"],
        Kind::Pacing => &["json"],
    };
    for extension in extensions {
        let path = id.file(dir, extension);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => files.push(path),
            Ok(_) => return Err(ErrorKind::InvalidInput.into()),
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    for file in files {
        fs::remove_file(file)?;
    }
    // An unused label is harmless, so do not report the deletion as failed.
    // A damaged index stays where it is until the next rename.
    if Metadata::load(dir).is_ok_and(|m| m.runs.contains_key(&id.stem())) {
        let _ = label(dir, id, Label::default());
    }
    Ok(())
}
