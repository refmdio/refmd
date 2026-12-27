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
                "- [{}] Checklist item {section}.{item} referencing `workspace_view_{item}` and [guide](https://refmd.io/guide/{section})\n",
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

/// Canonical size boundaries (10 KiB, 100 KiB, 1 MiB) for document equivalence
/// class benchmarks.
pub const DOC_SIZE_BOUNDARIES: [usize; 3] = [10 * 1024, 100 * 1024, 1024 * 1024];

/// Four structural Markdown document equivalence classes used to avoid
/// overfitting benchmarks to a single synthetic ASCII shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocClass {
    /// Natural ASCII paragraphs, headings, bullet lists, and `[[wikilinks]]`.
    ProseAscii,
    /// Dense GFM tables, task lists, blockquotes, and multi-language fenced code blocks.
    DenseGfmCode,
    /// 3-byte UTF-8 CJK prose, headings, and wikilinks without ASCII word boundaries.
    CjkMultibyte,
    /// Large structured YAML frontmatter (50+ properties, arrays, nested tags/aliases/dates) + body.
    HeavyFrontmatter,
}

impl DocClass {
    pub const ALL: [DocClass; 4] = [
        DocClass::ProseAscii,
        DocClass::DenseGfmCode,
        DocClass::CjkMultibyte,
        DocClass::HeavyFrontmatter,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            DocClass::ProseAscii => "prose_ascii",
            DocClass::DenseGfmCode => "dense_gfm_code",
            DocClass::CjkMultibyte => "cjk_multibyte",
            DocClass::HeavyFrontmatter => "heavy_frontmatter",
        }
    }
}

/// Generates a deterministic Markdown document belonging to `class` with
/// `len() >= target_bytes` (and tightly bounded above `target_bytes`).
pub fn generate_doc(class: DocClass, target_bytes: usize) -> String {
    match class {
        DocClass::ProseAscii => generate_prose_ascii(target_bytes),
        DocClass::DenseGfmCode => generate_dense_gfm_code(target_bytes),
        DocClass::CjkMultibyte => generate_cjk_multibyte(target_bytes),
        DocClass::HeavyFrontmatter => generate_heavy_frontmatter(target_bytes),
    }
}

fn generate_prose_ascii(target_bytes: usize) -> String {
    let mut doc = String::with_capacity(target_bytes + 1024);
    doc.push_str("# Collaborative Architecture Notes\n\n");
    let mut section = 0usize;
    while doc.len() < target_bytes {
        section += 1;
        doc.push_str(&format!("## Chapter {section}: Design Overview\n\n"));
        doc.push_str(&format!(
            "This chapter explains local-first synchronization, encrypted snapshots, and quarterly encryption audit across [[Note {:04}]] and [[Subsystem {:02}]].\n\n",
            section % 200,
            section % 16
        ));
        doc.push_str(&format!(
            "- Review [[Architecture Index]] for section {section} invariants.\n- Verify incremental persistence and backlink resolution in [[Workspace Graph]].\n\n"
        ));
    }
    doc
}

fn generate_dense_gfm_code(target_bytes: usize) -> String {
    let mut doc = String::with_capacity(target_bytes + 2048);
    doc.push_str("# GFM Tables, Tasks, and Multi-Language Code\n\n");
    let mut section = 0usize;
    while doc.len() < target_bytes {
        section += 1;
        doc.push_str(&format!("## Module {section}\n\n"));
        doc.push_str(&format!(
            "> Blockquote {section}: deterministic benchmark stress for GFM parser, syntax highlighting, and task scanners.\n\n"
        ));
        doc.push_str("| Stage | Latency (ms) | Status | Owner |\n| --- | ---: | :---: | --- |\n");
        for row in 0..4 {
            doc.push_str(&format!(
                "| pipeline_{section}_{row} | {} | {} | team-{} |\n",
                (row + 1) * 3,
                if row % 2 == 0 { "pass" } else { "pending" },
                (section + row) % 8
            ));
        }
        doc.push('\n');
        doc.push_str(&format!(
            "- [x] Task {section}.1: validate `table_cell_{section}` rendering\n- [ ] Task {section}.2: audit `fenced_block_{section}` tokenization\n\n"
        ));
        match section % 3 {
            0 => doc.push_str(&format!(
                "```rust\npub fn transform_{section}(buf: &[u8]) -> u64 {{\n    buf.iter().fold(0u64, |acc, &b| acc.wrapping_mul(31).wrapping_add(b as u64))\n}}\n```\n\n"
            )),
            1 => doc.push_str(&format!(
                "```elixir\ndefmodule Stage{section} do\n  def run(items), do: Enum.map(items, &(&1 * 2))\nend\n```\n\n"
            )),
            _ => doc.push_str(&format!(
                "```sql\nSELECT workspace, resource FROM documents WHERE kind = 'markdown' AND title LIKE 'Note {section}%';\n```\n\n"
            )),
        }
    }
    doc
}

fn generate_cjk_multibyte(target_bytes: usize) -> String {
    let mut doc = String::with_capacity(target_bytes + 1024);
    doc.push_str("# 日本語暗号化ワークスペース設計記録\n\n");
    let mut section = 0usize;
    while doc.len() < target_bytes {
        section += 1;
        doc.push_str(&format!("## 第{section}節 暗号化検索テストと同期処理\n\n"));
        doc.push_str(&format!(
            "暗号化された文書を複数端末で共同編集し、検索性能と描画遅延を継続的に計測します。関連資料は[[設計方針{section}]]および[[会議議事録{}]]を参照してください。\n\n",
            section % 32
        ));
        doc.push_str(
            "全角文字を中心とした段落構成により、バイト境界と文字境界の違いやトライグラム索引の挙動を検証します。\n\n",
        );
    }
    doc
}

fn generate_heavy_frontmatter(target_bytes: usize) -> String {
    let mut doc = String::with_capacity(target_bytes + 1024);
    doc.push_str("---\n");
    doc.push_str("title: Heavy Frontmatter Benchmark Document\n");
    doc.push_str("status: active\n");
    doc.push_str("created: 2026-01-15\n");
    doc.push_str("updated: 2026-12-20\n");
    doc.push_str("aliases:\n  - heavy-fm-primary\n  - heavy-fm-secondary\n  - heavy-fm-archive\n");
    doc.push_str("tags:\n  - architecture\n  - frontmatter\n  - performance\n  - metadata\n");
    for idx in 1..=52 {
        doc.push_str(&format!("prop_{idx:02}: value_{idx:02}_alpha\n"));
    }
    doc.push_str("reviewers:\n  - alice\n  - bob\n  - carol\n");
    doc.push_str("---\n\n# Heavy Frontmatter Body\n\n");
    let mut section = 0usize;
    while doc.len() < target_bytes {
        section += 1;
        doc.push_str(&format!(
            "## Metadata Section {section}\n\nStructured frontmatter document body paragraph {section} verifying `front_matter::parse_model` and metadata indexing latency across [[Meta Note {:03}]].\n\n",
            section % 100
        ));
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

/// Applies a deterministic byte-level mutation (bit flip, truncation, append,
/// slice deletion, window overwrite, or length-prefix corruption) to `seed`
/// for structure-aware property/fuzz testing.
pub fn mutate_bytes(seed: &[u8], op: u8, pos: usize, extra: &[u8]) -> Vec<u8> {
    let mut out = seed.to_vec();
    if out.is_empty() {
        out.extend_from_slice(extra);
        return out;
    }
    let idx = pos % out.len();
    match op % 6 {
        0 => out[idx] ^= 1u8 << ((op >> 3) & 7),
        1 => out.truncate(idx),
        2 => out.extend_from_slice(if extra.is_empty() { &[0x42] } else { extra }),
        3 => {
            let end = (idx + 1 + (extra.len() % 16)).min(out.len());
            out.drain(idx..end);
        }
        4 => {
            for (i, &b) in extra.iter().enumerate() {
                if idx + i < out.len() {
                    out[idx + i] = b;
                }
            }
        }
        _ => {
            let pattern: &[u8] = match (op >> 3) % 4 {
                0 => &[0xff, 0xff],
                1 => &[0x00, 0x00, 0x00, 0x00],
                2 => &[0x7f, 0xff, 0xff, 0xff],
                _ => &[0xff, 0xff, 0xff, 0xff],
            };
            for (i, &b) in pattern.iter().enumerate() {
                if idx + i < out.len() {
                    out[idx + i] = b;
                }
            }
        }
    }
    if out == seed {
        out[idx] ^= 0x01;
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
pub fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

/// Discovers a built `.wasm` plugin from `REFMD_PLUGIN_DIR` (if explicitly set
/// by the caller) or `priv/static/plugins/web/manifest.json`.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_official_wasm(plugin_id: &str, crate_name: &str) -> Option<Vec<u8>> {
    if let Ok(dir) = std::env::var("REFMD_PLUGIN_DIR") {
        let p = std::path::Path::new(&dir).join(format!("{crate_name}.wasm"));
        if let Ok(bytes) = std::fs::read(p) {
            return Some(bytes);
        }
    }
    let root = repo_root();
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
pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

#[cfg(not(target_arch = "wasm32"))]
pub fn duration_ms(duration: std::time::Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[cfg(not(target_arch = "wasm32"))]
pub fn report_durations(name: &str, samples: &[std::time::Duration]) {
    if samples.is_empty() {
        return;
    }
    let count = samples.len();
    let mut vals: Vec<f64> = samples.iter().map(|d| duration_ms(*d)).collect();
    vals.sort_by(|a, b| a.total_cmp(b));
    let p50 = quantile(&vals, 0.50);
    let p95 = quantile(&vals, 0.95);
    let max = *vals.last().unwrap();
    println!("{name:<58} n={count:<4} p50={p50:>9.2} ms  p95={p95:>9.2} ms  max={max:>9.2} ms");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantile_matches_hyndman_fan_type_7() {
        assert!((quantile(&[42.0], 0.50) - 42.0).abs() < 1e-12);
        let even = [10.0, 20.0, 30.0, 40.0];
        assert!((quantile(&even, 0.0) - 10.0).abs() < 1e-12);
        assert!((quantile(&even, 0.25) - 17.5).abs() < 1e-12);
        assert!((quantile(&even, 0.50) - 25.0).abs() < 1e-12);
        assert!((quantile(&even, 0.75) - 32.5).abs() < 1e-12);
        assert!((quantile(&even, 0.95) - 38.5).abs() < 1e-12);
        assert!((quantile(&even, 1.0) - 40.0).abs() < 1e-12);
    }

    #[test]
    fn document_equivalence_classes_hit_size_boundaries_deterministically() {
        for class in DocClass::ALL {
            for target in DOC_SIZE_BOUNDARIES {
                let first = generate_doc(class, target);
                let second = generate_doc(class, target);
                assert_eq!(first, second, "non-deterministic output for {class:?}");
                assert!(
                    first.len() >= target,
                    "{class:?} at {target} bytes produced only {} bytes",
                    first.len()
                );
                assert!(
                    first.len() <= target + 4096,
                    "{class:?} at {target} bytes overshot target too far: {} bytes",
                    first.len()
                );

                match class {
                    DocClass::ProseAscii => {
                        assert!(first.is_ascii());
                        assert!(first.contains("[[Note "));
                    }
                    DocClass::DenseGfmCode => {
                        assert!(first.contains("| Stage |"));
                        assert!(first.contains("- [x]"));
                        assert!(first.contains("```rust"));
                    }
                    DocClass::CjkMultibyte => {
                        assert!(!first.is_ascii());
                        assert!(first.contains("暗号化検索テスト"));
                    }
                    DocClass::HeavyFrontmatter => {
                        assert!(first.starts_with("---\n"));
                        assert!(first.contains("prop_52: value_52_alpha"));
                    }
                }
            }
        }
    }
}
