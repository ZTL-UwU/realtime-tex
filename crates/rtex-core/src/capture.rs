//! Running an instrumented full LuaLaTeX pass (`rtex-capture`) and reading its results.

use crate::proc::{Child, Command, ExitStatus, Stdio};
use crate::texlive::TexLive;
use anyhow::{bail, Context, Result};
use rtex_dl::{DisplayList, Sp};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Nfss {
    pub enc: Option<String>,
    pub family: Option<String>,
    pub series: Option<String>,
    pub shape: Option<String>,
    pub size: Option<String>,
    pub baselineskip: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ParaBegin {
    pub line: i64,
    pub nest: i64,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub font: Option<i64>,
    #[serde(default)]
    pub nfss: Nfss,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub mathversion: Option<String>,
    /// `\if@nobreak` at paragraph start (true right after a heading).
    #[serde(default)]
    pub nobreak: bool,
    /// Unit the paragraph belongs to.
    #[serde(default)]
    pub unit: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Placement {
    pub page: i64,
    /// 1-based row index within the unit.
    #[serde(default)]
    pub row: i64,
    /// Capture paragraph sequence number of the row's line (0 for display rows), and its line index.
    #[serde(default)]
    pub par: i64,
    #[serde(default)]
    pub line: i64,
    pub x: Sp,
    pub y: Sp,
    pub w: Sp,
    pub h: Sp,
    pub d: Sp,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GroupState {
    #[serde(default)]
    pub nfss: Nfss,
    #[serde(default)]
    pub color: Option<String>,
}

thread_local! {
    /// The tables read so far, by their JSON, while a capture is read.
    static TABLES: std::cell::RefCell<HashMap<String, Arc<dyn std::any::Any>>> = Default::default();
}

/// Most units have the same registers as others, so equal tables are kept once.
fn shared<'de, D, T>(d: D) -> Result<Arc<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Serialize + 'static,
{
    use serde::de::Error;
    let table = T::deserialize(d)?;
    let key = serde_json::to_string(&table).map_err(D::Error::custom)?;
    TABLES.with_borrow_mut(|tables| {
        let new = || Arc::new(Arc::new(table)) as Arc<dyn std::any::Any>;
        let found = tables.entry(key).or_insert_with(new);
        found
            .downcast_ref::<Arc<T>>()
            .cloned()
            .ok_or_else(|| D::Error::custom("a table of another kind"))
    })
}

/// A fast-path unit as seen by the capture run: a top-level paragraph, a block environment
/// or a heading, with the state in force when it began and where its rows were shipped.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CapturedUnit {
    pub uid: i64,
    /// "par" | "env" | "heading"
    pub kind: String,
    /// Environment or sectioning command name for env/heading units.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub file: Option<String>,
    pub begin_line: i64,
    #[serde(default)]
    pub end_line: Option<i64>,
    /// The file of `end_line` when it is not `file`: an `\input` file's last paragraph goes on
    /// after it.
    #[serde(default)]
    pub end_file: Option<String>,
    #[serde(default)]
    pub nest: i64,
    #[serde(default)]
    pub seqs: Vec<i64>,
    #[serde(default)]
    pub placements: Vec<Placement>,
    #[serde(default)]
    pub rows: i64,
    /// Counter values that changed since the previous unit (delta encoding; see `abs_counters`).
    /// An empty Lua table arrives as `[]`, hence the loose type.
    #[serde(default)]
    pub counters: serde_json::Value,
    /// Counters the unit advanced: name → value at the unit's end (absent when none).
    #[serde(default)]
    pub advanced: Option<BTreeMap<String, i64>>,
    /// `\the<counter>` bodies that changed since the previous unit (delta; see `abs_thefmt`).
    #[serde(default)]
    pub thefmt: serde_json::Value,
    /// Absolute `\the<counter>` bodies at unit begin (filled by `CaptureJson::finalize`).
    #[serde(skip)]
    pub abs_thefmt: Arc<BTreeMap<String, String>>,
    /// Meanings of the macros the body (re)defines that changed since the previous unit (delta).
    #[serde(default)]
    pub macros: serde_json::Value,
    /// Absolute meanings at unit begin (filled by `CaptureJson::finalize`).
    #[serde(skip)]
    pub abs_macros: Arc<BTreeMap<String, String>>,
    #[serde(default)]
    pub everypar: String,
    #[serde(default)]
    pub nobreak: bool,
    #[serde(default)]
    pub afterindent: bool,
    #[serde(default)]
    pub noskipsec: bool,
    /// A heading the class sets run-in (`\paragraph`, IEEEtran's `\subsubsection`): its title
    /// goes into the next paragraph or list item, whose lines the unit has.
    #[serde(default)]
    pub runin: bool,
    #[serde(default)]
    pub nfss: Nfss,
    #[serde(default)]
    pub color: Option<String>,
    /// A paragraph after which a group was still open: the font and color in that group (`nfss`
    /// and `color` are the ones outside of it).
    #[serde(default)]
    pub group: Option<GroupState>,
    #[serde(default, deserialize_with = "shared")]
    pub ints: Arc<BTreeMap<String, i64>>,
    #[serde(default, deserialize_with = "shared")]
    pub dims: Arc<BTreeMap<String, i64>>,
    #[serde(default, deserialize_with = "shared")]
    pub glues: Arc<BTreeMap<String, Vec<f64>>>,
    #[serde(default)]
    pub parshape: Option<serde_json::Value>,
    /// Absolute counter values at unit begin (filled by `CaptureJson::finalize`).
    #[serde(skip)]
    pub abs_counters: Arc<BTreeMap<String, i64>>,
}

impl CapturedParagraph {
    /// How many lines the \parshape beside a wrapfig figure describes (0 elsewhere).
    pub fn line_widths(&self) -> usize {
        self.parshape
            .as_ref()
            .and_then(|s| s.as_array())
            .map_or(0, Vec::len)
    }
}

/// A paragraph as seen by `pre_linebreak_filter` in the instrumented run, with its context.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CapturedParagraph {
    pub seq: i64,
    pub groupcode: String,
    pub nest: i64,
    pub end_line: i64,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub lines: Option<i64>,
    #[serde(default, deserialize_with = "shared")]
    pub ints: Arc<BTreeMap<String, i64>>,
    #[serde(default, deserialize_with = "shared")]
    pub dims: Arc<BTreeMap<String, i64>>,
    #[serde(default, deserialize_with = "shared")]
    pub glues: Arc<BTreeMap<String, Vec<f64>>>,
    #[serde(default)]
    pub parshape: Option<serde_json::Value>,
    #[serde(default)]
    pub everypar: String,
    #[serde(default)]
    pub flags: BTreeMap<String, i64>,
    #[serde(default)]
    pub begin: Option<ParaBegin>,
    #[serde(default)]
    pub placements: Option<Vec<Placement>>,
}

impl CapturedParagraph {
    pub fn is_top_level(&self) -> bool {
        self.groupcode.is_empty() && self.nest == 1
    }
    /// Source line range (1-based, inclusive start, inclusive end as reported by the filter).
    pub fn start_line(&self) -> Option<i64> {
        self.begin.as_ref().map(|b| b.line)
    }
    /// The context the fast server needs (serialized as the `ctx` of a `context` request).
    pub fn context_json(&self) -> serde_json::Value {
        serde_json::json!({
            "ints": self.ints, "dims": self.dims, "glues": self.glues,
            "parshape": self.parshape, "everypar": self.everypar,
            "begin": self.begin,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CaptureJson {
    pub version: i64,
    pub jobname: String,
    pub pages: i64,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub paragraphs: Vec<CapturedParagraph>,
    #[serde(default)]
    pub units: Vec<CapturedUnit>,
    /// LaTeX counter names known to the document (from `\cl@@ckpt`).
    #[serde(default)]
    pub counters: Vec<String>,
    /// Where this pass drew each picture environment (`file:line` → position), for the
    /// picture cache. An empty Lua table arrives as `[]`, hence the loose type.
    #[serde(default)]
    pub pics: serde_json::Value,
    /// Keys of cached pictures whose skipped body did not end on the line the source scan
    /// predicted (the cache forgets them; see `piccache::PicCache::absorb`).
    #[serde(default)]
    pub pic_mismatch: Vec<String>,
}

impl CaptureJson {
    /// Reads what a pass wrote.
    pub fn read(path: &Path) -> Result<CaptureJson> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let read = serde_json::from_str(&text);
        TABLES.take();
        let mut json: CaptureJson =
            read.with_context(|| format!("parsing capture json {}", path.display()))?;
        json.finalize();
        Ok(json)
    }

    /// `pics` as a map (empty when the pass recorded none).
    pub fn recorded_pics(&self) -> BTreeMap<String, crate::piccache::RecordedPic> {
        serde_json::from_value(self.pics.clone()).unwrap_or_default()
    }

    /// Reconstruct absolute counter values from the per-unit deltas (units are in document order).
    pub fn finalize(&mut self) {
        let mut acc: Arc<BTreeMap<String, i64>> = Default::default();
        let mut fmt: Arc<BTreeMap<String, String>> = Default::default();
        let mut mac: Arc<BTreeMap<String, String>> = Default::default();
        // units share a table until one changes it, and the deltas are not needed again
        for u in &mut self.units {
            if let serde_json::Value::Object(m) = std::mem::take(&mut u.counters) {
                for (k, v) in m {
                    if let Some(n) = v.as_i64() {
                        Arc::make_mut(&mut acc).insert(k, n);
                    }
                }
            }
            if let serde_json::Value::Object(m) = std::mem::take(&mut u.thefmt) {
                for (k, v) in m {
                    if let serde_json::Value::String(b) = v {
                        Arc::make_mut(&mut fmt).insert(k, b);
                    }
                }
            }
            if let serde_json::Value::Object(m) = std::mem::take(&mut u.macros) {
                for (k, v) in m {
                    if let serde_json::Value::String(b) = v {
                        Arc::make_mut(&mut mac).insert(k, b);
                    }
                }
            }
            u.abs_counters = acc.clone();
            u.abs_thefmt = fmt.clone();
            u.abs_macros = mac.clone();
        }
    }
    pub fn unit(&self, uid: i64) -> Option<&CapturedUnit> {
        self.units.iter().find(|u| u.uid == uid)
    }
}

#[derive(Debug)]
pub struct CaptureResult {
    pub out_dir: PathBuf,
    pub jobname: String,
    pub json: CaptureJson,
    pub pdf: PathBuf,
    pub log: PathBuf,
    pub wall: std::time::Duration,
    pub exit_ok: bool,
}

impl CaptureResult {
    pub fn page(&self, n: i64) -> Result<DisplayList> {
        Ok(DisplayList::from_binary(&self.page_bytes(n)?)?)
    }
    /// The capture's binary display list of page `n`.
    pub fn page_bytes(&self, n: i64) -> Result<Vec<u8>> {
        let p = self
            .out_dir
            .join(format!("{}.rtex-page{}.bin", self.jobname, n));
        std::fs::read(&p).with_context(|| format!("reading {}", p.display()))
    }
    pub fn paragraph(&self, seq: i64) -> Option<&CapturedParagraph> {
        self.json.paragraphs.iter().find(|p| p.seq == seq)
    }
}

/// Run `lualatex '\RequirePackage{rtex-capture}\input{main}'` in `src_dir`, writing to `out_dir`.
/// `instrumented=false` runs the same build without the capture package (clean reference).
pub fn run_capture(
    tl: &TexLive,
    src_dir: &Path,
    main: &str,
    out_dir: &Path,
    instrumented: bool,
) -> Result<CaptureResult> {
    run_capture_with(tl, src_dir, main, out_dir, instrumented, "", None)
}

/// `run_capture` with extra unit environments (comma separated, `$RTEX_UNIT_ENVS`): theorem-like
/// environments the capture should treat as units. A run that takes longer than `limit` is
/// killed and fails.
pub fn run_capture_with(
    tl: &TexLive,
    src_dir: &Path,
    main: &str,
    out_dir: &Path,
    instrumented: bool,
    unit_envs: &str,
    limit: Option<Duration>,
) -> Result<CaptureResult> {
    crate::proc::block_on(run_capture_async(
        tl,
        src_dir,
        main,
        out_dir,
        instrumented,
        unit_envs,
        limit,
    ))
}

pub(crate) async fn run_capture_async(
    tl: &TexLive,
    src_dir: &Path,
    main: &str,
    out_dir: &Path,
    instrumented: bool,
    unit_envs: &str,
    limit: Option<Duration>,
) -> Result<CaptureResult> {
    let (mut cmd, jobname, out_dir) =
        capture_command(tl, src_dir, main, out_dir, instrumented, unit_envs)?;
    let hook = crate::texlive::INPUT_PATH_HOOK;
    cmd.arg(if instrumented {
        format!("{hook}\\RequirePackage{{rtex-capture}}\\input{{{main}}}")
    } else {
        format!("{hook}\\input{{{main}}}")
    });
    let t0 = Instant::now();
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = crate::texlive::spawn(&mut cmd).context("spawning lualatex")?;
    let (status, stdout) = wait_within(&mut child, limit).await?;
    collect_capture(
        &out_dir,
        &jobname,
        instrumented,
        status,
        &stdout,
        t0.elapsed(),
    )
}

/// Wait for a pass's lualatex, reading its stdout (a full pipe would block it). After `limit`
/// it is killed and the pass fails: a document can loop forever (`\directlua{while true do
/// end}`), and nothing else stops a pass.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn wait_within(
    child: &mut Child,
    limit: Option<Duration>,
) -> Result<(ExitStatus, Vec<u8>)> {
    let mut so = child
        .stdout
        .take()
        .context("lualatex without a stdout pipe")?;
    let (tx, rx) = crossbeam_channel::bounded(1);
    std::thread::spawn(move || {
        use std::io::Read;
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        tx.send(b).ok();
    });
    // stdout closes when lualatex exits
    let stdout = match limit {
        None => rx.recv().unwrap_or_default(),
        Some(limit) => match rx.recv_timeout(limit) {
            Ok(b) => b,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                bail!(
                    "lualatex was stopped after {} s, the time limit of a pass (does the document \
                     loop forever?)",
                    limit.as_secs_f64()
                );
            }
        },
    };
    Ok((child.wait().context("waiting for lualatex")?, stdout))
}

#[cfg(target_family = "wasm")]
pub(crate) async fn wait_within(
    child: &mut Child,
    limit: Option<Duration>,
) -> Result<(ExitStatus, Vec<u8>)> {
    use std::task::Poll;
    let t0 = Instant::now();
    if let Some(l) = limit {
        child.kill_after(l);
    }
    let status = std::future::poll_fn(|_| match child.try_wait() {
        Ok(Some(s)) if s.code().is_some() => Poll::Ready(Ok(s)),
        // killed by the host, or late
        Ok(s) if s.is_some() || limit.is_some_and(|l| t0.elapsed() > l) => {
            let _ = child.kill();
            Poll::Ready(Err(anyhow::anyhow!(
                "lualatex was stopped after {} s, the time limit of a pass (does the document \
                 loop forever?)",
                limit.unwrap_or_default().as_secs_f64()
            )))
        }
        Ok(_) => Poll::Pending,
        Err(e) => Poll::Ready(Err(e.into())),
    })
    .await?;
    Ok((status, child.output_so_far()))
}

/// The lualatex command for a pass over `src_dir`, without its final `\input` argument.
/// Returns (command, jobname, canonical out_dir).
pub fn capture_command(
    tl: &TexLive,
    src_dir: &Path,
    main: &str,
    out_dir: &Path,
    instrumented: bool,
    unit_envs: &str,
) -> Result<(Command, String, std::path::PathBuf)> {
    std::fs::create_dir_all(out_dir)?;
    let out_dir = crate::paths::canonical(out_dir)?;
    crate::background::mirror_dirs(src_dir, &out_dir, 0)?;
    let jobname = Path::new(main)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("main")
        .to_string();
    // a run that ends in the preamble (\stop) writes no capture: never collect the last one's
    let _ = std::fs::remove_file(out_dir.join(format!("{jobname}.rtex.json")));
    // nor its PDF: a run that stops before its first page writes none
    let _ = std::fs::remove_file(out_dir.join(format!("{jobname}.pdf")));
    // nor a page of the pass that ran here before, should this run fail to write one
    let page_prefix = format!("{jobname}.rtex-page");
    for e in std::fs::read_dir(&out_dir)?.flatten() {
        if e.file_name().to_string_lossy().starts_with(&page_prefix) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let mut cmd = tl.lualatex_cmd(src_dir);
    cmd.arg("-interaction=nonstopmode")
        .arg("-file-line-error")
        .arg(format!("--jobname={jobname}"))
        .arg(format!(
            "--output-directory={}",
            crate::paths::tex(&out_dir)
        ))
        .env("RTEX_CAPTURE_DIR", &out_dir)
        .env("RTEX_UNIT_ENVS", unit_envs);
    let _ = instrumented;
    Ok((cmd, jobname, out_dir))
}

/// Read the outputs of a finished pass (log, PDF, capture JSON when instrumented).
pub fn collect_capture(
    out_dir: &Path,
    jobname: &str,
    instrumented: bool,
    status: ExitStatus,
    stdout: &[u8],
    wall: std::time::Duration,
) -> Result<CaptureResult> {
    let (exit_ok, exit_code) = (status.success(), status.code());
    // killed by a signal (a CPU limit, the OOM killer): its outputs are partial, whatever
    // pages it wrote
    if exit_code.is_none() {
        bail!("lualatex was killed ({status})");
    }
    let log = out_dir.join(format!("{jobname}.log"));
    let pdf = out_dir.join(format!("{jobname}.pdf"));
    let json = if instrumented {
        let jp = out_dir.join(format!("{jobname}.rtex.json"));
        if !jp.exists() {
            bail!(
                "capture run produced no {}; lualatex exit {:?}\n{}",
                jp.display(),
                exit_code,
                String::from_utf8_lossy(stdout)
                    .chars()
                    .rev()
                    .take(2000)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            );
        }
        {
            CaptureJson::read(&jp)?
        }
    } else {
        CaptureJson {
            jobname: jobname.to_string(),
            ..Default::default()
        }
    };
    Ok(CaptureResult {
        out_dir: out_dir.to_path_buf(),
        jobname: jobname.to_string(),
        json,
        pdf,
        log,
        wall,
        exit_ok,
    })
}
