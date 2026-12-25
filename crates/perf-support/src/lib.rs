//! Shared, dependency-light performance metric aggregation, JSONL emission,
//! and deterministic Markdown workload generators used across all RefMD Rust
//! crates (`[dev-dependencies]` only).
//!
//! Single canonical Rust implementation of Hyndman & Fan type-7 linear
//! interpolation quantiles, summary statistics, and schema v3 JSONL records.

pub use serde_json::{Value, json};

/// Metadata describing a single performance metric.
pub struct MetricSpec<'a> {
    pub suite: &'a str,
    pub layer: &'a str,
    pub perspective: &'a str,
    pub platform: &'a str,
    pub scenario: Option<&'a str>,
    pub name: &'a str,
    pub label: &'a str,
    pub target: Option<f64>,
    pub meta: Value,
}

/// Deterministic xorshift64* PRNG for repeatable benchmark corpora.
pub struct Rng(pub u64);

impl Rng {
    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

const SYLLABLES: &[&str] = &[
    "ka", "ri", "to", "men", "sa", "lo", "ver", "en", "tion", "al", "pro", "con", "de", "in", "ex",
    "per", "ma", "ne", "ri", "ty", "an", "or", "us", "is", "ble", "ment", "ing", "er",
];

const JAPANESE: &[&str] = &[
    "暗号化された文書を共同で編集します。",
    "会議の議事録は来週までに共有してください。",
    "設計の方針について意見をまとめました。",
    "検索の性能を測定し、結果を記録します。",
];

/// Deterministic Markdown corpus with Zipf-like English words, Japanese prose,
/// code fences, and known search needles (`reviewed`, `encryption audit`,
/// `zanzibarquux`).
pub struct Corpus {
    words: Vec<String>,
}

impl Corpus {
    pub fn new(rng: &mut Rng) -> Self {
        let mut words = Vec::with_capacity(4000);
        for _ in 0..4000 {
            let mut word = String::new();
            for _ in 0..(2 + rng.below(3)) {
                word.push_str(SYLLABLES[rng.below(SYLLABLES.len())]);
            }
            words.push(word);
        }
        Self { words }
    }

    pub fn word(&self, rng: &mut Rng) -> &str {
        let index = (rng.below(self.words.len()) * rng.below(self.words.len())) / self.words.len();
        &self.words[index]
    }

    pub fn sentence(&self, rng: &mut Rng) -> String {
        let length = 6 + rng.below(14);
        let mut sentence = String::new();
        for i in 0..length {
            if i > 0 {
                sentence.push(' ');
            }
            sentence.push_str(self.word(rng));
        }
        sentence.push('.');
        sentence
    }

    pub fn document(&self, rng: &mut Rng, index: usize, target: usize) -> String {
        let mut text = format!("# Notes {index}\n\n");
        while text.len() < target {
            match rng.below(10) {
                0 => text.push_str(&format!("## {}\n\n", self.sentence(rng))),
                1 => {
                    for _ in 0..(2 + rng.below(4)) {
                        text.push_str(&format!("- {}\n", self.sentence(rng)));
                    }
                    text.push('\n');
                }
                2 => text.push_str(&format!(
                    "```rust\nfn {}() -> u32 {{ {} }}\n```\n\n",
                    self.word(rng),
                    rng.below(1000)
                )),
                3 if index.is_multiple_of(5) => {
                    text.push_str(JAPANESE[rng.below(JAPANESE.len())]);
                    text.push_str("\n\n");
                }
                _ => {
                    for _ in 0..(2 + rng.below(4)) {
                        text.push_str(&self.sentence(rng));
                        text.push(' ');
                    }
                    text.push_str("\n\n");
                }
            }
        }
        text.push_str("Status: reviewed.\n");
        if index % 100 == 7 {
            text.push_str("Contains the quarterly encryption audit.\n");
        }
        if index == 4242 {
            text.push_str("The needle is zanzibarquux.\n");
        }
        text
    }
}

/// Generates a deterministic Markdown document of at least `target_bytes`
/// containing YAML frontmatter, headings, inline styles, CJK prose, checklists,
/// Markdown tables, and Rust fenced code blocks.
pub fn large_markdown_doc(target_bytes: usize) -> String {
    let mut doc = String::with_capacity(target_bytes + 4096);
    doc.push_str(
        "---\ntitle: Performance Benchmark Note\nstatus: in-progress\ntags:\n  - architecture\n  - performance\npriority: 2\n---\n\n# Performance Benchmark Document\n\n",
    );
    let mut section = 0usize;
    while doc.len() < target_bytes {
        section += 1;
        doc.push_str(&format!("## Section {section}: Subsystem Overview\n\n"));
        for p in 0..3 {
            doc.push_str(&format!(
                "Paragraph {section}.{p} discusses **end-to-end encryption**, *CRDT synchronization*, `LoroDoc::from_snapshot`, and Note {:04} Project with #perf and #topic-{}.\n\n",
                (section * 7 + p) % 500,
                section % 12
            ));
        }
        if section.is_multiple_of(4) {
            doc.push_str(
                "暗号化された文書を共同で編集し、検索性能とフレーム描画時間を計測します。\n\n",
            );
        }
        for item in 0..4 {
            doc.push_str(&format!(
                "- [{}] Checklist item {section}.{item} referencing `workspace_view_{item}` and [docs](https://refmd.io/docs/{section})\n",
                if item % 2 == 0 { "x" } else { " " }
            ));
        }
        doc.push('\n');
        if section.is_multiple_of(5) {
            doc.push_str("| Component | Latency | Notes |\n| --- | ---: | --- |\n");
            for r in 0..4 {
                doc.push_str(&format!(
                    "| Stage {section}.{r} | {} ms | Encrypted sync step {r} |\n",
                    (r + 1) * 4
                ));
            }
            doc.push('\n');
        }
        if section.is_multiple_of(3) {
            doc.push_str("```rust\n");
            doc.push_str(&format!(
                "pub fn process_section_{section}(input: &[u8], limit: usize) -> Vec<u8> {{\n"
            ));
            doc.push_str("    let mut out = Vec::with_capacity(input.len().min(limit));\n");
            doc.push_str("    for (idx, &byte) in input.iter().enumerate() {\n");
            doc.push_str("        if idx >= limit { break; }\n");
            doc.push_str("        out.push(byte ^ 0x5A);\n");
            doc.push_str("    }\n");
            doc.push_str("    out\n}\n```\n\n");
        }
    }
    doc
}

/// Linearly interpolated quantile (Hyndman & Fan type 7, matching NumPy/R and
/// `PerfHarness.Schema`). `sorted` must be non-empty and sorted ascending.
pub fn quantile(sorted: &[f64], q: f64) -> f64 {
    let count = sorted.len();
    assert!(count > 0, "quantile requires at least one sample");
    if count == 1 {
        return sorted[0];
    }
    let pos = (count as f64 - 1.0) * q;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - lo as f64;
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

/// Builds a canonical schema-v3 JSON record for a vector of millisecond samples.
pub fn build_samples_record(
    spec: &MetricSpec<'_>,
    mut vals: Vec<f64>,
) -> (Value, f64, f64, f64, f64) {
    assert!(!vals.is_empty(), "metric {} had no samples", spec.name);
    vals.sort_by(|a, b| a.total_cmp(b));
    let count = vals.len();
    let min_ms = vals[0];
    let p25 = quantile(&vals, 0.25);
    let p50 = quantile(&vals, 0.50);
    let p75 = quantile(&vals, 0.75);
    let p95 = quantile(&vals, 0.95);
    let max_ms = vals[count - 1];
    let mean = vals.iter().sum::<f64>() / count as f64;
    let var = if count > 1 {
        vals.iter()
            .map(|v| {
                let d = v - mean;
                d * d
            })
            .sum::<f64>()
            / (count - 1) as f64
    } else {
        0.0
    };
    let stddev = var.sqrt();
    let iqr = p75 - p25;
    let cv_pct = if mean > 0.0 {
        (stddev / mean) * 100.0
    } else {
        0.0
    };
    let record = json!({
        "suite": spec.suite,
        "layer": spec.layer,
        "perspective": spec.perspective,
        "platform": spec.platform,
        "scenario": spec.scenario,
        "comparable": true,
        "name": spec.name,
        "label": spec.label,
        "unit": "ms",
        "n": count,
        "min": min_ms,
        "p50": p50,
        "p95": p95,
        "max": max_ms,
        "mean": mean,
        "stddev": stddev,
        "iqr": iqr,
        "cv_pct": cv_pct,
        "target": spec.target,
        "meta": spec.meta,
    });
    (record, p50, p95, max_ms, cv_pct)
}

/// Builds a canonical schema-v3 JSON record for a single scalar value.
pub fn build_scalar_record(spec: &MetricSpec<'_>, unit: &str, value: f64) -> Value {
    json!({
        "suite": spec.suite,
        "layer": spec.layer,
        "perspective": spec.perspective,
        "platform": spec.platform,
        "scenario": spec.scenario,
        "comparable": true,
        "name": spec.name,
        "label": spec.label,
        "unit": unit,
        "n": 1,
        "min": value,
        "p50": value,
        "p95": value,
        "max": value,
        "mean": value,
        "stddev": 0.0,
        "iqr": 0.0,
        "cv_pct": 0.0,
        "target": spec.target,
        "meta": spec.meta,
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

/// Discovers a built official `.wasm` plugin from `REFMD_PLUGIN_DIR`,
/// `plugins/target/wasm32-wasip1/release/`, or `priv/static/plugins/web/manifest.json`.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_official_wasm(plugin_id: &str, crate_name: &str) -> Option<Vec<u8>> {
    if let Ok(dir) = std::env::var("REFMD_PLUGIN_DIR") {
        let p = std::path::Path::new(&dir).join(format!("{crate_name}.wasm"));
        if let Ok(bytes) = std::fs::read(p) {
            return Some(bytes);
        }
    }
    let root = repo_root();
    let target_path = root
        .join("plugins/target/wasm32-wasip1/release")
        .join(format!("{crate_name}.wasm"));
    if let Ok(bytes) = std::fs::read(target_path) {
        return Some(bytes);
    }
    let web_dir = root.join("priv/static/plugins/web");
    let manifest_bytes = std::fs::read(web_dir.join("manifest.json")).ok()?;
    let manifest_json: Value = serde_json::from_slice(&manifest_bytes).ok()?;
    let plugins = manifest_json.get("plugins")?.as_array()?;
    for entry in plugins {
        if entry.get("id").and_then(Value::as_str) == Some(plugin_id)
            && let Some(file) = entry.get("file").and_then(Value::as_str)
            && let Ok(bytes) = std::fs::read(web_dir.join(file))
        {
            return Some(bytes);
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
pub fn is_full_mode() -> bool {
    std::env::var("REFMD_PERF_MODE").is_ok_and(|mode| mode == "full")
}

#[cfg(not(target_arch = "wasm32"))]
pub fn time<T>(f: impl FnOnce() -> T) -> (T, std::time::Duration) {
    let started = std::time::Instant::now();
    let value = f();
    (value, started.elapsed())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn emit_durations(spec: MetricSpec<'_>, samples: Vec<std::time::Duration>) -> f64 {
    let vals: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    emit_samples_ms(spec, vals)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn emit_samples_ms(spec: MetricSpec<'_>, vals: Vec<f64>) -> f64 {
    let count = vals.len();
    let (record, p50, p95, max_ms, cv_pct) = build_samples_record(&spec, vals);
    println!(
        "[perf] {:<42} n={count:<4} p50={p50:>9.2} ms  p95={p95:>9.2} ms  max={max_ms:>9.2} ms  cv={cv_pct:>4.0}%  ({})",
        spec.name, spec.label
    );
    append_jsonl(&record);
    p50
}

#[cfg(not(target_arch = "wasm32"))]
pub fn emit_scalar(spec: MetricSpec<'_>, unit: &str, value: f64) {
    println!(
        "[perf] {:<42} val={value:>10.2} {unit}  ({})",
        spec.name, spec.label
    );
    let record = build_scalar_record(&spec, unit, value);
    append_jsonl(&record);
}

#[cfg(not(target_arch = "wasm32"))]
fn append_jsonl(record: &Value) {
    if let Ok(path) = std::env::var("REFMD_PERF_OUT")
        && !path.is_empty()
    {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open REFMD_PERF_OUT");
        writeln!(file, "{record}").expect("write perf metric");
    }
}
