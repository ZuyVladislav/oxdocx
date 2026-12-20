//! OxDocx CLI: pure Rust headless DOCX (OOXML) to PDF & PDF/A-2b direct layout engine.
use oxdocx::{CommentsMode, CompileOptions, EnvOptions, OxDocxEngine, PdfStandardMode, RevisionsMode};
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::time::Instant;

const PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    Help,
    Version,
    Single {
        input: PathBuf,
        output: PathBuf,
        opts: CliOptions,
    },
    Batch {
        pairs: Vec<(PathBuf, PathBuf)>,
        parallel: bool,
        opts: CliOptions,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct CliOptions {
    font_dirs: Vec<PathBuf>,
    pure_rust: bool,
    gdi_mode: Option<String>,
    metrics_json: bool,
    pdf_a: bool,
    revisions: RevisionsMode,
    comments: CommentsMode,
    eval_fields: bool,
    max_memory_mb: Option<u64>,
    jobs: Option<usize>,
}

impl CliOptions {
    fn compile_options(&self) -> CompileOptions {
        CompileOptions {
            pdf_standard: if self.pdf_a {
                PdfStandardMode::PdfA2b
            } else {
                PdfStandardMode::Standard
            },
            revisions: self.revisions,
            comments: self.comments,
            eval_fields: self.eval_fields,
        }
    }
}

struct JobResult {
    ok: bool,
    input: PathBuf,
    output: Option<PathBuf>,
    pages: usize,
    elapsed_s: f64,
    parse_s: f64,
    layout_s: f64,
    warnings: Vec<String>,
    error: Option<String>,
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn job_to_json(r: &JobResult, pure_rust: bool, pdf_a: bool) -> String {
    let warns = r
        .warnings
        .iter()
        .map(|w| format!("\"{}\"", json_escape(w)))
        .collect::<Vec<_>>()
        .join(",");
    let err = match &r.error {
        Some(e) => format!("\"{}\"", json_escape(e)),
        None => "null".to_string(),
    };
    let out_str = r
        .output
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!(
        "{{\"ok\":{},\"input\":\"{}\",\"output\":\"{}\",\"pages\":{},\"elapsed_s\":{:.4},\"parse_s\":{:.4},\"layout_s\":{:.4},\"pure_rust\":{},\"pdf_a\":{},\"warnings\":[{}],\"error\":{}}}",
        r.ok,
        json_escape(&r.input.to_string_lossy()),
        json_escape(&out_str),
        r.pages,
        r.elapsed_s,
        r.parse_s,
        r.layout_s,
        pure_rust,
        pdf_a,
        warns,
        err
    )
}

fn run_one(
    engine: &OxDocxEngine,
    input: &Path,
    output: &Path,
    c_opts: &CompileOptions,
) -> JobResult {
    match engine.compile_docx_to_pdf(input, c_opts) {
        Ok(out) => {
            let elapsed_s = out.parse_s + out.layout_s;
            if let Some(parent) = output.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = std::fs::create_dir_all(parent);
                }
            }
            if let Err(e) = std::fs::write(output, &out.pdf) {
                return JobResult {
                    ok: false,
                    input: input.to_path_buf(),
                    output: Some(output.to_path_buf()),
                    pages: out.pages,
                    elapsed_s,
                    parse_s: out.parse_s,
                    layout_s: out.layout_s,
                    warnings: out.warnings,
                    error: Some(format!("write_pdf_failed:{e}")),
                };
            }
            JobResult {
                ok: true,
                input: input.to_path_buf(),
                output: Some(output.to_path_buf()),
                pages: out.pages,
                elapsed_s,
                parse_s: out.parse_s,
                layout_s: out.layout_s,
                warnings: out.warnings,
                error: None,
            }
        }
        Err(e) => JobResult {
            ok: false,
            input: input.to_path_buf(),
            output: Some(output.to_path_buf()),
            pages: 0,
            elapsed_s: 0.0,
            parse_s: 0.0,
            layout_s: 0.0,
            warnings: Vec::new(),
            error: Some(e),
        },
    }
}

fn usage_text() -> String {
    format!(
        "OxDocx {PKG_VERSION} - Pure Rust headless DOCX to PDF & PDF/A-2b layout engine\n\
\n\
USAGE:\n\
  oxdocx [OPTIONS] <input.docx> <output.pdf>\n\
  oxdocx --batch [--parallel] [OPTIONS] <in1.docx>=<out1.pdf> [<in2.docx>=<out2.pdf> ...]\n\
\n\
OPTIONS:\n\
  -h, --help                     Show this help message and exit\n\
  -V, --version                  Show version and exit\n\
  --font-dir <PATH>              Add font directory (repeatable; highest priority)\n\
  --pure-rust                    Disable OS proprietary font APIs (portable open-font mode)\n\
  --gdi-metrics <MODE>           Glyph advance mode: off | quant | tnr | all\n\
  --pdf-a                        Export archival PDF/A-2b (ISO 19005-2)\n\
  --revisions <MODE>             accept | reject | markup | markup-format (default: accept)\n\
  --comments <MODE>              hide | inline | endnotes | margin (default: hide)\n\
  --eval-fields                  Refresh supported dynamic fields with cached results\n\
  --metrics-json                 Emit structured JSON metrics to stdout\n\
  --batch                        Convert multiple <in.docx>=<out.pdf> pairs with shared FontIndex\n\
  --parallel                     Enable multi-threaded batch conversion (requires --batch)\n\
  --max-memory-mb <MB>           Memory budget in MiB (overrides Linux cgroup auto-detection)\n\
  --jobs <N>                     Max concurrent worker threads and batch wave width\n\
\n\
EXIT CODES:\n\
  0  Success\n\
  1  Document parsing, rendering, or I/O error\n\
  2  Invalid command-line arguments"
    )
}

fn parse_cli_args(args: &[String]) -> Result<CliAction, String> {
    if args.is_empty() {
        return Ok(CliAction::Help);
    }
    let mut is_batch = false;
    let mut parallel = false;
    let mut opts = CliOptions::default();
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--batch" => {
                is_batch = true;
                i += 1;
            }
            "--parallel" => {
                parallel = true;
                i += 1;
            }
            "--pure-rust" => {
                opts.pure_rust = true;
                i += 1;
            }
            "--direct-layout" => {
                // Direct layout is the sole engine in OxDocx v2; accept flag as a no-op.
                i += 1;
            }
            "--pdf-a" => {
                opts.pdf_a = true;
                i += 1;
            }
            "--eval-fields" => {
                opts.eval_fields = true;
                i += 1;
            }
            "--revisions" | "--comments" => {
                let value = args.get(i + 1).ok_or_else(|| format!("missing value for {a}"))?;
                if a == "--revisions" {
                    opts.revisions = value.parse().map_err(|e| format!("{a}: {e}"))?;
                } else {
                    opts.comments = value.parse().map_err(|e| format!("{a}: {e}"))?;
                }
                i += 2;
            }
            "--metrics-json" => {
                opts.metrics_json = true;
                i += 1;
            }
            "--font-dir" => {
                if i + 1 >= args.len() {
                    return Err("missing value for --font-dir".to_string());
                }
                opts.font_dirs.push(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--gdi-metrics" => {
                if i + 1 >= args.len() {
                    return Err("missing value for --gdi-metrics".to_string());
                }
                let mode = args[i + 1].to_ascii_lowercase();
                if !matches!(mode.as_str(), "off" | "quant" | "tnr" | "all") {
                    return Err(format!(
                        "invalid --gdi-metrics value '{mode}' (expected: off|quant|tnr|all)"
                    ));
                }
                opts.gdi_mode = Some(mode);
                i += 2;
            }
            "--max-memory-mb" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing value for --max-memory-mb".to_string())?;
                opts.max_memory_mb = Some(parse_positive_u64("--max-memory-mb", raw)?);
                i += 2;
            }
            "--jobs" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing value for --jobs".to_string())?;
                opts.jobs = Some(parse_positive_usize("--jobs", raw)?);
                i += 2;
            }
            s if s.starts_with("--font-dir=") => {
                let val = &s["--font-dir=".len()..];
                if val.is_empty() {
                    return Err("empty value for --font-dir=".to_string());
                }
                opts.font_dirs.push(PathBuf::from(val));
                i += 1;
            }
            s if s.starts_with("--gdi-metrics=") => {
                let mode = s["--gdi-metrics=".len()..].to_ascii_lowercase();
                if !matches!(mode.as_str(), "off" | "quant" | "tnr" | "all") {
                    return Err(format!(
                        "invalid --gdi-metrics value '{mode}' (expected: off|quant|tnr|all)"
                    ));
                }
                opts.gdi_mode = Some(mode);
                i += 1;
            }
            s if s.starts_with("--revisions=") => {
                opts.revisions = s["--revisions=".len()..]
                    .parse()
                    .map_err(|e| format!("--revisions: {e}"))?;
                i += 1;
            }
            s if s.starts_with("--comments=") => {
                opts.comments = s["--comments=".len()..]
                    .parse()
                    .map_err(|e| format!("--comments: {e}"))?;
                i += 1;
            }
            s if s.starts_with("--max-memory-mb=") => {
                let val = &s["--max-memory-mb=".len()..];
                opts.max_memory_mb = Some(parse_positive_u64("--max-memory-mb", val)?);
                i += 1;
            }
            s if s.starts_with("--jobs=") => {
                let val = &s["--jobs=".len()..];
                opts.jobs = Some(parse_positive_usize("--jobs", val)?);
                i += 1;
            }
            s if s.starts_with('-') => {
                return Err(format!("unknown option: {s}"));
            }
            _ => {
                positionals.push(args[i].clone());
                i += 1;
            }
        }
    }

    if is_batch {
        if positionals.is_empty() {
            return Err("no <input.docx>=<output.pdf> pairs specified for --batch".to_string());
        }
        let mut pairs = Vec::with_capacity(positionals.len());
        for p in positionals {
            let Some((inp, out)) = p.split_once('=') else {
                return Err(format!("invalid batch pair (expected in=out): {p}"));
            };
            if inp.is_empty() || out.is_empty() {
                return Err(format!("empty path in batch pair: {p}"));
            }
            pairs.push((PathBuf::from(inp), PathBuf::from(out)));
        }
        return Ok(CliAction::Batch {
            pairs,
            parallel,
            opts,
        });
    }

    if parallel {
        return Err("--parallel requires --batch".to_string());
    }
    if positionals.len() != 2 {
        return Err(format!(
            "expected <input.docx> <output.pdf>, got {} positional argument(s)",
            positionals.len()
        ));
    }
    Ok(CliAction::Single {
        input: PathBuf::from(&positionals[0]),
        output: PathBuf::from(&positionals[1]),
        opts,
    })
}

fn parse_positive_u64(flag: &str, raw: &str) -> Result<u64, String> {
    let v = raw
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("invalid {flag} value '{raw}' (expected positive integer)"))?;
    if v == 0 {
        return Err(format!("invalid {flag} value '{raw}' (must be >= 1)"));
    }
    Ok(v)
}

fn parse_positive_usize(flag: &str, raw: &str) -> Result<usize, String> {
    let v = raw
        .trim()
        .parse::<usize>()
        .map_err(|_| format!("invalid {flag} value '{raw}' (expected positive integer)"))?;
    if v == 0 {
        return Err(format!("invalid {flag} value '{raw}' (must be >= 1)"));
    }
    Ok(v)
}

const LOW_MEMORY_LIMIT_MB: u64 = 768;
const LOW_MEMORY_WAVE_BUDGET_BYTES: u64 = 2_000_000;
const LOW_MEMORY_SMALL_DOC_BYTES: u64 = 256 * 1024;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const CGROUP_UNLIMITED_THRESHOLD_BYTES: u64 = 1u64 << 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BatchWavePolicy {
    wave_budget_bytes: u64,
    max_per_wave: usize,
    solo_threshold_bytes: Option<u64>,
}

fn is_non_raster_media_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        ".svg", ".wmf", ".emf", ".bin", ".ole", ".xml", ".rels", ".txt", ".wav", ".mp3", ".mp4",
        ".m4a", ".avi", ".mov", ".pdf",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn estimate_docx_memory_weight(path: &Path) -> u64 {
    if let Ok(f) = std::fs::File::open(path) {
        if let Ok(mut z) = zip::ZipArchive::new(f) {
            let mut xml_bytes = 0u64;
            let mut media_bytes = 0u64;
            for idx in 0..z.len() {
                let Ok(entry) = z.by_index_raw(idx) else {
                    continue;
                };
                let Ok(name) = entry.name() else {
                    continue;
                };
                let name = name.as_ref();
                if name.eq_ignore_ascii_case("word/document.xml") {
                    xml_bytes = xml_bytes.saturating_add(entry.size());
                } else if name
                    .get(..11)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("word/media/"))
                    && !name.ends_with('/')
                    && !is_non_raster_media_entry(name)
                {
                    media_bytes = media_bytes.saturating_add(entry.size());
                }
            }
            let total = xml_bytes.saturating_add(media_bytes.saturating_mul(4));
            if total > 0 {
                return total;
            }
        }
    }
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_cgroup_v2_memory_max(content: &str) -> Option<u64> {
    let trimmed = content.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("max") {
        return None;
    }
    let bytes = trimmed.parse::<u64>().ok()?;
    (bytes > 0 && bytes < CGROUP_UNLIMITED_THRESHOLD_BYTES).then_some(bytes)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_cgroup_v1_memory_limit(content: &str) -> Option<u64> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.parse::<u64>().ok()?;
    (bytes > 0 && bytes < CGROUP_UNLIMITED_THRESHOLD_BYTES).then_some(bytes)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_proc_self_cgroup_path<'a>(
    content: &'a str,
    v1_controller: Option<&str>,
) -> Option<&'a str> {
    for line in content.lines() {
        let mut parts = line.splitn(3, ':');
        let hierarchy = parts.next()?;
        let controllers = parts.next()?;
        let path = parts.next()?.trim();
        if path.is_empty() || path == "/" {
            continue;
        }
        match v1_controller {
            None => {
                if hierarchy == "0" && controllers.is_empty() {
                    return Some(path);
                }
            }
            Some(target) => {
                if controllers.split(',').any(|c| c == target) {
                    return Some(path);
                }
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn detect_cgroup_memory_limit_bytes() -> Option<u64> {
    let mut best: Option<u64> = None;
    let mut consider = |candidate: Option<u64>| {
        if let Some(val) = candidate {
            best = Some(best.map_or(val, |cur| cur.min(val)));
        }
    };

    if let Ok(raw) = std::fs::read_to_string("/sys/fs/cgroup/memory.max") {
        consider(parse_cgroup_v2_memory_max(&raw));
    }

    let proc_cgroup = std::fs::read_to_string("/proc/self/cgroup").ok();
    if let Some(ref cg) = proc_cgroup
        && let Some(mut rel) = parse_proc_self_cgroup_path(cg, None)
    {
        loop {
            let path = format!("/sys/fs/cgroup{rel}/memory.max");
            if let Ok(raw) = std::fs::read_to_string(&path) {
                consider(parse_cgroup_v2_memory_max(&raw));
            }
            match rel.rfind('/') {
                Some(0) | None => break,
                Some(pos) => rel = &rel[..pos],
            }
        }
    }

    if let Ok(raw) = std::fs::read_to_string("/sys/fs/cgroup/memory/memory.limit_in_bytes") {
        consider(parse_cgroup_v1_memory_limit(&raw));
    }

    if let Some(ref cg) = proc_cgroup
        && let Some(mut rel) = parse_proc_self_cgroup_path(cg, Some("memory"))
    {
        loop {
            let path = format!("/sys/fs/cgroup/memory{rel}/memory.limit_in_bytes");
            if let Ok(raw) = std::fs::read_to_string(&path) {
                consider(parse_cgroup_v1_memory_limit(&raw));
            }
            match rel.rfind('/') {
                Some(0) | None => break,
                Some(pos) => rel = &rel[..pos],
            }
        }
    }

    best
}

#[cfg(not(target_os = "linux"))]
fn detect_cgroup_memory_limit_bytes() -> Option<u64> {
    None
}

fn resolve_effective_memory_limit_mb(
    cli_max_memory_mb: Option<u64>,
    cgroup_limit_bytes: Option<u64>,
) -> Option<u64> {
    cli_max_memory_mb.or_else(|| cgroup_limit_bytes.map(|b| (b / (1024 * 1024)).max(1)))
}

fn compute_batch_wave_policy(
    effective_mem_mb: Option<u64>,
    cli_jobs: Option<usize>,
    is_gnu_linux: bool,
) -> BatchWavePolicy {
    let mut policy = if effective_mem_mb.is_some_and(|mb| mb <= LOW_MEMORY_LIMIT_MB) {
        BatchWavePolicy {
            wave_budget_bytes: LOW_MEMORY_WAVE_BUDGET_BYTES,
            max_per_wave: 2,
            solo_threshold_bytes: Some(LOW_MEMORY_SMALL_DOC_BYTES),
        }
    } else if is_gnu_linux {
        BatchWavePolicy {
            wave_budget_bytes: 24_000_000,
            max_per_wave: 8,
            solo_threshold_bytes: None,
        }
    } else {
        BatchWavePolicy {
            wave_budget_bytes: 48_000_000,
            max_per_wave: 24,
            solo_threshold_bytes: None,
        }
    };
    if let Some(jobs) = cli_jobs {
        policy.max_per_wave = policy.max_per_wave.min(jobs.max(1));
    }
    policy
}

fn configure_runtime_limits(effective_mem_mb: Option<u64>, cli_jobs: Option<usize>) {
    let low_mem = effective_mem_mb.is_some_and(|mb| mb <= LOW_MEMORY_LIMIT_MB);

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if low_mem {
        unsafe extern "C" {
            fn mallopt(param: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
        }
        const M_TRIM_THRESHOLD: std::ffi::c_int = -1;
        const M_MMAP_THRESHOLD: std::ffi::c_int = -3;
        const M_ARENA_MAX: std::ffi::c_int = -8;

        unsafe {
            if std::env::var_os("MALLOC_MMAP_THRESHOLD_").is_none() {
                mallopt(M_MMAP_THRESHOLD, 131_072);
            }
            if std::env::var_os("MALLOC_TRIM_THRESHOLD_").is_none() {
                mallopt(M_TRIM_THRESHOLD, 131_072);
            }
            if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
                mallopt(M_ARENA_MAX, 2);
            }
        }
    }

    let target_threads = if let Some(jobs) = cli_jobs {
        Some(jobs.max(1))
    } else if low_mem && std::env::var_os("RAYON_NUM_THREADS").is_none() {
        Some(2)
    } else {
        None
    };
    if let Some(n) = target_threads {
        let _ = rayon::ThreadPoolBuilder::new().num_threads(n).build_global();
    }
}

fn trim_heap_after_wave() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        unsafe {
            malloc_trim(0);
        }
    }
}

fn plan_memory_bounded_waves_with_policy(
    items: &[(usize, u64)],
    policy: BatchWavePolicy,
) -> Vec<Vec<usize>> {
    let mut order: Vec<(usize, u64)> = items.to_vec();
    order.sort_by(|a, b| b.1.cmp(&a.1));
    let mut q = std::collections::VecDeque::from(order);
    let mut waves: Vec<Vec<usize>> = Vec::new();
    let max_per_wave = policy.max_per_wave.max(1);
    while let Some((first_idx, first_sz)) = q.pop_front() {
        let mut wave = vec![first_idx];
        let mut used = first_sz;
        let solo = policy
            .solo_threshold_bytes
            .is_some_and(|thresh| first_sz >= thresh);
        if !solo {
            while wave.len() < max_per_wave {
                if let Some(pos) = q.iter().position(|&(_, sz)| {
                    policy.solo_threshold_bytes.is_none_or(|t| sz < t)
                        && used.saturating_add(sz) <= policy.wave_budget_bytes
                }) {
                    let (idx, sz) = q.remove(pos).unwrap();
                    wave.push(idx);
                    used = used.saturating_add(sz);
                } else {
                    break;
                }
            }
        }
        waves.push(wave);
    }
    waves
}

#[cfg(test)]
fn plan_memory_bounded_waves(
    items: &[(usize, u64)],
    wave_budget_bytes: u64,
    max_per_wave: usize,
) -> Vec<Vec<usize>> {
    plan_memory_bounded_waves_with_policy(
        items,
        BatchWavePolicy {
            wave_budget_bytes,
            max_per_wave,
            solo_threshold_bytes: None,
        },
    )
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let action = match parse_cli_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}\n\nRun 'oxdocx --help' for usage.");
            std::process::exit(2);
        }
    };

    match action {
        CliAction::Help => {
            println!("{}", usage_text());
        }
        CliAction::Version => {
            println!("oxdocx {PKG_VERSION}");
        }
        CliAction::Batch {
            pairs,
            parallel,
            opts,
        } => {
            let effective_mem_mb = resolve_effective_memory_limit_mb(
                opts.max_memory_mb,
                detect_cgroup_memory_limit_bytes(),
            );
            configure_runtime_limits(effective_mem_mb, opts.jobs);

            let t_all = Instant::now();
            let t_init = Instant::now();
            let c_opts = opts.compile_options();
            let env_opts = EnvOptions {
                font_dirs: opts.font_dirs,
                pure_rust: opts.pure_rust,
                gdi_mode: opts.gdi_mode,
            };
            let engine = OxDocxEngine::new(env_opts);
            let init_s = t_init.elapsed().as_secs_f64();

            let results: Vec<JobResult> = if parallel {
                const GNU_LINUX: bool = cfg!(all(target_os = "linux", target_env = "gnu"));
                let policy = compute_batch_wave_policy(effective_mem_mb, opts.jobs, GNU_LINUX);
                if effective_mem_mb.is_some_and(|mb| mb <= LOW_MEMORY_LIMIT_MB) {
                    let sized: Vec<(usize, u64)> = pairs
                        .par_iter()
                        .enumerate()
                        .map(|(idx, (inp, _))| (idx, estimate_docx_memory_weight(inp)))
                        .collect();
                    let waves = plan_memory_bounded_waves_with_policy(&sized, policy);
                    let mut indexed: Vec<(usize, JobResult)> = Vec::with_capacity(pairs.len());
                    for (wi, wave) in waves.iter().enumerate() {
                        let wave_res: Vec<(usize, JobResult)> = wave
                            .par_iter()
                            .map(|&idx| {
                                let (ref inp, ref out_p) = pairs[idx];
                                (idx, run_one(&engine, inp, out_p, &c_opts))
                            })
                            .collect();
                        indexed.extend(wave_res);
                        if wi + 1 < waves.len() {
                            trim_heap_after_wave();
                        }
                    }
                    indexed.sort_by_key(|(idx, _)| *idx);
                    indexed.into_iter().map(|(_, r)| r).collect()
                } else {
                    pairs
                        .par_iter()
                        .map(|(inp, out_p)| run_one(&engine, inp, out_p, &c_opts))
                        .collect()
                }
            } else {
                let n = pairs.len();
                pairs
                    .iter()
                    .enumerate()
                    .map(|(idx, (inp, out_p))| {
                        let r = run_one(&engine, inp, out_p, &c_opts);
                        if idx + 1 < n {
                            trim_heap_after_wave();
                        }
                        r
                    })
                    .collect()
            };

            let total_s = t_all.elapsed().as_secs_f64();
            let ok_cnt = results.iter().filter(|r| r.ok).count();
            let total_pages: usize = results.iter().map(|r| r.pages).sum();
            let pps = if total_s > 0.0 {
                total_pages as f64 / total_s
            } else {
                0.0
            };

            if opts.metrics_json {
                let jobs_json = results
                    .iter()
                    .map(|r| job_to_json(r, opts.pure_rust, opts.pdf_a))
                    .collect::<Vec<_>>()
                    .join(",");
                println!(
                    "{{\"ok\":{},\"total\":{},\"passed\":{},\"pages\":{},\"elapsed_s\":{:.4},\"init_s\":{:.4},\"pages_per_sec\":{:.2},\"parallel\":{},\"pure_rust\":{},\"pdf_a\":{},\"jobs\":[{}]}}",
                    ok_cnt == results.len(),
                    results.len(),
                    ok_cnt,
                    total_pages,
                    total_s,
                    init_s,
                    pps,
                    parallel,
                    opts.pure_rust,
                    opts.pdf_a,
                    jobs_json
                );
            } else {
                for r in &results {
                    let out_disp = r
                        .output
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();
                    if r.ok {
                        println!(
                            "OK   {:.3}s (parse {:.3}s + layout {:.3}s, {}p) | {}",
                            r.elapsed_s, r.parse_s, r.layout_s, r.pages, out_disp
                        );
                    } else {
                        eprintln!(
                            "FAIL {:.3}s | {} | {}",
                            r.elapsed_s,
                            r.input.display(),
                            r.error.as_deref().unwrap_or("unknown")
                        );
                    }
                }
                println!(
                    "BATCH DONE: {}/{} ok | {} pages in {:.3}s ({:.1} p/s, init {:.3}s, parallel={}, pure_rust={}, pdf_a={})",
                    ok_cnt,
                    results.len(),
                    total_pages,
                    total_s,
                    pps,
                    init_s,
                    parallel,
                    opts.pure_rust,
                    opts.pdf_a
                );
            }

            if ok_cnt != results.len() {
                std::process::exit(1);
            }
        }
        CliAction::Single {
            input,
            output,
            opts,
        } => {
            let effective_mem_mb = resolve_effective_memory_limit_mb(
                opts.max_memory_mb,
                detect_cgroup_memory_limit_bytes(),
            );
            configure_runtime_limits(effective_mem_mb, opts.jobs);
            let c_opts = opts.compile_options();
            let engine = OxDocxEngine::new(EnvOptions {
                font_dirs: opts.font_dirs.clone(),
                pure_rust: opts.pure_rust,
                gdi_mode: opts.gdi_mode.clone(),
            });
            let res = run_one(&engine, &input, &output, &c_opts);
            if opts.metrics_json {
                println!("{}", job_to_json(&res, opts.pure_rust, opts.pdf_a));
            } else if res.ok {
                println!(
                    "OK {:.3}s (parse {:.3}s + layout {:.3}s, {}p) -> {}",
                    res.elapsed_s,
                    res.parse_s,
                    res.layout_s,
                    res.pages,
                    output.display()
                );
            } else {
                eprintln!(
                    "FAIL {:.3}s -> {}",
                    res.elapsed_s,
                    res.error.as_deref().unwrap_or("unknown")
                );
            }
            if !res.ok {
                std::process::exit(1);
            }
        }
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn sv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn evaluate_fields_is_opt_in_for_cached_results() {
        let CliAction::Single { opts, .. } =
            parse_cli_args(&sv(&["a.docx", "a.pdf"])).unwrap()
        else {
            panic!("single-file action expected");
        };
        assert!(!opts.compile_options().eval_fields);
        let CliAction::Batch { opts, .. } =
            parse_cli_args(&sv(&["--batch", "--eval-fields", "a.docx=a.pdf"])).unwrap()
        else {
            panic!("batch action expected");
        };
        assert!(opts.compile_options().eval_fields);
    }

    #[test]
    fn cli_parses_review_modes() {
        let args = sv(&[
            "--batch",
            "--parallel",
            "--revisions=reject",
            "--comments",
            "endnotes",
            "a.docx=a.pdf",
        ]);
        let CliAction::Batch { opts, .. } = parse_cli_args(&args).unwrap() else {
            panic!("batch expected");
        };
        let modes = opts.compile_options();
        assert_eq!(modes.revisions, RevisionsMode::Reject);
        assert_eq!(modes.comments, CommentsMode::Endnotes);
        let CliAction::Single { opts, .. } =
            parse_cli_args(&sv(&["--comments=margin", "a.docx", "a.pdf"])).unwrap()
        else {
            panic!("single conversion expected");
        };
        assert_eq!(opts.compile_options().comments, CommentsMode::Margin);
        assert_eq!(
            "markup-format".parse::<RevisionsMode>().unwrap(),
            RevisionsMode::MarkupWithFormatting
        );
        assert!(parse_cli_args(&sv(&["--comments=invalid", "a.docx", "a.pdf"])).is_err());
        assert!(parse_cli_args(&sv(&["--revisions"])).is_err());
    }

    #[test]
    fn cli_parses_help_and_version() {
        assert_eq!(parse_cli_args(&sv(&[])).unwrap(), CliAction::Help);
        assert_eq!(parse_cli_args(&sv(&["--help"])).unwrap(), CliAction::Help);
        assert_eq!(parse_cli_args(&sv(&["-h"])).unwrap(), CliAction::Help);
        assert_eq!(parse_cli_args(&sv(&["--version"])).unwrap(), CliAction::Version);
        assert_eq!(parse_cli_args(&sv(&["-V"])).unwrap(), CliAction::Version);
    }

    #[test]
    fn cli_parses_single_with_all_public_flags() {
        let act = parse_cli_args(&sv(&[
            "--pure-rust",
            "--direct-layout",
            "--pdf-a",
            "--font-dir",
            "/usr/share/fonts/liberation",
            "--font-dir=/opt/fonts",
            "--gdi-metrics",
            "quant",
            "--metrics-json",
            "in.docx",
            "out.pdf",
        ]))
        .unwrap();
        assert_eq!(
            act,
            CliAction::Single {
                input: PathBuf::from("in.docx"),
                output: PathBuf::from("out.pdf"),
                opts: CliOptions {
                    font_dirs: vec![
                        PathBuf::from("/usr/share/fonts/liberation"),
                        PathBuf::from("/opt/fonts"),
                    ],
                    pure_rust: true,
                    gdi_mode: Some("quant".to_string()),
                    metrics_json: true,
                    pdf_a: true,
                    ..CliOptions::default()
                },
            }
        );
    }

    #[test]
    fn cli_parses_batch_and_rejects_invalid_args() {
        let act = parse_cli_args(&sv(&[
            "--batch",
            "--parallel",
            "--pure-rust",
            "--pdf-a",
            "--metrics-json",
            "a.docx=a.pdf",
            "b.docx=b.pdf",
        ]))
        .unwrap();
        match act {
            CliAction::Batch {
                pairs,
                parallel,
                opts,
            } => {
                assert_eq!(pairs.len(), 2);
                assert!(parallel);
                assert!(opts.pure_rust);
                assert!(opts.pdf_a);
                assert!(opts.metrics_json);
            }
            other => panic!("expected Batch, got {other:?}"),
        }

        assert!(parse_cli_args(&sv(&["--unknown-flag", "a.docx", "a.pdf"])).is_err());
        assert!(parse_cli_args(&sv(&["--gdi-metrics", "bogus", "a.docx", "a.pdf"])).is_err());
        assert!(parse_cli_args(&sv(&["--parallel", "a.docx", "a.pdf"])).is_err());
        assert!(parse_cli_args(&sv(&["--batch", "no_equals_sign"])).is_err());
        assert!(parse_cli_args(&sv(&["only_one_arg.docx"])).is_err());
    }

    #[test]
    fn json_escape_handles_quotes_backslashes_and_controls() {
        assert_eq!(json_escape(r#"C:\dir\"a""#), r#"C:\\dir\\\"a\""#);
        assert_eq!(json_escape("line1\nline2\t\r"), "line1\\nline2\\t\\r");
    }

    #[test]
    fn plan_memory_bounded_waves_respects_budget_and_covers_all_docs() {
        let items = vec![
            (0, 7_800_000),
            (1, 5_300_000),
            (2, 3_600_000),
            (3, 3_200_000),
            (4, 200_000),
            (5, 150_000),
            (6, 100_000),
        ];
        let waves = plan_memory_bounded_waves(&items, 14_500_000, 128);
        assert!(
            waves.len() >= 2,
            "20.3 MB total XML must split into >=2 waves under 14.5 MB budget: {waves:?}"
        );
        for w in &waves {
            let sum: u64 = w.iter().map(|&i| items[i].1).sum();
            if w.len() > 1 {
                assert!(sum <= 14_500_000, "multi-doc wave exceeded budget: {sum}");
            }
        }
        let mut flat: Vec<usize> = waves.into_iter().flatten().collect();
        flat.sort();
        assert_eq!(flat, vec![0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn estimate_docx_memory_weight_falls_back_cleanly_on_missing_file() {
        assert_eq!(
            estimate_docx_memory_weight(Path::new("nonexistent_oxdocx_probe_999.docx")),
            0
        );
    }

    #[test]
    fn estimate_docx_memory_weight_includes_raster_media_and_ignores_non_raster() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let tmp = std::env::temp_dir().join(format!(
            "oxdocx_mem_weight_test_{}.docx",
            std::process::id()
        ));
        {
            let f = std::fs::File::create(&tmp).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            z.start_file("word/document.xml", opts).unwrap();
            z.write_all(&vec![b'x'; 10_000]).unwrap();
            z.start_file("word/media/photo.jpeg", opts).unwrap();
            z.write_all(&vec![b'y'; 50_000]).unwrap();
            z.start_file("word/media/diagram.svg", opts).unwrap();
            z.write_all(&vec![b'z'; 40_000]).unwrap();
            z.finish().unwrap();
        }
        assert_eq!(estimate_docx_memory_weight(&tmp), 210_000);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn parses_cgroup_v1_and_v2_memory_limits_and_paths() {
        assert_eq!(parse_cgroup_v2_memory_max("max\n"), None);
        assert_eq!(parse_cgroup_v2_memory_max("536870912\n"), Some(536_870_912));
        assert_eq!(parse_cgroup_v2_memory_max("0"), None);

        assert_eq!(
            parse_cgroup_v1_memory_limit("9223372036854771712\n"),
            None
        );
        assert_eq!(
            parse_cgroup_v1_memory_limit("536870912\n"),
            Some(536_870_912)
        );

        let proc_v2 = "0::/system.slice/docker-abc.scope\n";
        assert_eq!(
            parse_proc_self_cgroup_path(proc_v2, None),
            Some("/system.slice/docker-abc.scope")
        );
        let proc_v1 = "5:memory:/kubepods/pod123\n2:cpu,cpuacct:/kubepods/pod123\n";
        assert_eq!(
            parse_proc_self_cgroup_path(proc_v1, Some("memory")),
            Some("/kubepods/pod123")
        );

        assert_eq!(
            resolve_effective_memory_limit_mb(None, Some(512 * 1024 * 1024)),
            Some(512)
        );
        assert_eq!(
            resolve_effective_memory_limit_mb(Some(384), Some(512 * 1024 * 1024)),
            Some(384)
        );
    }

    #[test]
    fn low_memory_policy_isolates_heavy_docs_and_caps_small_waves() {
        let p512 = compute_batch_wave_policy(Some(512), None, true);
        assert_eq!(p512.wave_budget_bytes, 2_000_000);
        assert_eq!(p512.max_per_wave, 2);
        assert_eq!(p512.solo_threshold_bytes, Some(256 * 1024));

        let items = vec![
            (0, 20_000_000),
            (1, 500_000),
            (2, 120_000),
            (3, 80_000),
            (4, 40_000),
        ];
        let waves = plan_memory_bounded_waves_with_policy(&items, p512);
        assert_eq!(waves, vec![vec![0], vec![1], vec![2, 3], vec![4]]);

        let p_jobs1 = compute_batch_wave_policy(Some(512), Some(1), true);
        assert_eq!(p_jobs1.max_per_wave, 1);
        let waves1 = plan_memory_bounded_waves_with_policy(&items, p_jobs1);
        assert_eq!(waves1.len(), 5);
    }

    #[test]
    fn cli_parses_max_memory_mb_and_jobs_flags() {
        let act = parse_cli_args(&sv(&[
            "--batch",
            "--parallel",
            "--max-memory-mb",
            "512",
            "--jobs=2",
            "a.docx=a.pdf",
        ]))
        .unwrap();
        let CliAction::Batch { opts, .. } = act else {
            panic!("expected Batch");
        };
        assert_eq!(opts.max_memory_mb, Some(512));
        assert_eq!(opts.jobs, Some(2));

        let act2 = parse_cli_args(&sv(&[
            "--max-memory-mb=768",
            "--jobs",
            "4",
            "a.docx",
            "a.pdf",
        ]))
        .unwrap();
        let CliAction::Single { opts, .. } = act2 else {
            panic!("expected Single");
        };
        assert_eq!(opts.max_memory_mb, Some(768));
        assert_eq!(opts.jobs, Some(4));

        assert!(parse_cli_args(&sv(&["--max-memory-mb", "0", "a.docx", "a.pdf"])).is_err());
        assert!(parse_cli_args(&sv(&["--jobs", "0", "a.docx", "a.pdf"])).is_err());
        assert!(parse_cli_args(&sv(&["--max-memory-mb=abc", "a.docx", "a.pdf"])).is_err());
        assert!(parse_cli_args(&sv(&["--jobs=xyz", "a.docx", "a.pdf"])).is_err());
    }
}
