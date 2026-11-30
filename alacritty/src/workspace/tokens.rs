//! Token accounting for jcode threads, measured from what jcode itself records.
//!
//! - Per provider call, jcode stores `token_usage {prompt_tokens, input_tokens, output_tokens,
//!   cache_read_input_tokens, cache_creation_input_tokens}` on assistant messages in the
//!   session JSON (snapshot) and its `.journal.jsonl` (appends since the snapshot).
//!   `prompt_tokens` is the full context sent on that call, so the latest one is the live
//!   context size of the thread.
//! - jcode's TUI status line shows `used/budget` (e.g. `98.3k/400k`); `parse_status_usage`
//!   reads that from the pane's screen when present.
//! - Only file tails are read (`TAIL_JSON` / `TAIL_JOURNAL`), so totals cover the recent
//!   window of a long thread and are labeled as such.
//! - Optimizer findings measure text sizes; tokens are estimated as chars / 4 and always
//!   labeled "est.".

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::workspace::jconfig;
use crate::workspace::projects::extract_json_string;

/// Bytes read from the end of a session snapshot / journal.
pub const TAIL_JSON: u64 = 4 * 1024 * 1024;
pub const TAIL_JOURNAL: u64 = 2 * 1024 * 1024;
/// A single tool output above this (est. tokens) is flagged.
pub const BIG_TOOL_TOKENS: usize = 4_000;
/// A single pasted user message above this (est. tokens) is flagged.
pub const BIG_PASTE_TOKENS: usize = 3_000;
/// AGENTS.md style files above this (est. tokens) are flagged.
pub const BIG_INSTRUCTIONS_TOKENS: usize = 2_000;

/// chars / 4 token estimate (rounded up).
pub fn estimate_tokens(chars: usize) -> usize {
    chars.div_ceil(4)
}

/// Compact token count: 950, 3.1k, 98.3k, 1.0M.
pub fn fmt_tokens(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 1_000_000 {
        let k = n as f64 / 1_000.0;
        if k < 100.0 { format!("{k:.1}k") } else { format!("{k:.0}k") }
    } else {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
}

impl Usage {
    /// Context tokens sent on this call.
    pub fn context(&self) -> u64 {
        if self.prompt_tokens > 0 {
            self.prompt_tokens
        } else {
            self.input_tokens + self.cache_read_input_tokens + self.cache_creation_input_tokens
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub calls: usize,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub last: Option<Usage>,
    pub peak_context: u64,
}

impl Totals {
    fn add(&mut self, u: Usage) {
        self.calls += 1;
        self.input += u.input_tokens;
        self.output += u.output_tokens;
        self.cache_read += u.cache_read_input_tokens;
        self.cache_write += u.cache_creation_input_tokens;
        self.peak_context = self.peak_context.max(u.context());
        self.last = Some(u);
    }

    /// Share of prompt tokens served from the provider cache.
    pub fn cache_hit_rate(&self) -> Option<f64> {
        let prompt = self.input + self.cache_read + self.cache_write;
        (prompt > 0).then(|| self.cache_read as f64 / prompt as f64)
    }
}

/// Measured size findings in the scanned window (est. tokens = chars / 4).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Findings {
    /// (tool name, est. tokens) for tool outputs above `BIG_TOOL_TOKENS`.
    pub big_tool_outputs: Vec<(String, usize)>,
    /// (file path, times read, est. tokens of the repeat reads).
    pub repeated_reads: Vec<(String, usize, usize)>,
    /// Est. tokens of each pasted user message above `BIG_PASTE_TOKENS`.
    pub big_pastes: Vec<usize>,
    /// jcode's own compaction summary, if the thread was compacted.
    pub compaction_summary: Option<String>,
    /// Last few real user prompts (newest last), trimmed.
    pub recent_prompts: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SessionReport {
    pub id: String,
    pub model: Option<String>,
    #[allow(dead_code)]
    pub provider_key: Option<String>,
    pub totals: Totals,
    pub findings: Findings,
    /// True when only the tail of the session was scanned.
    pub truncated: bool,
    pub file_len: u64,
}

/// Index of the closing quote of the JSON string whose opening quote is at `open`.
fn string_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut i = open + 1;
    let mut escaped = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if !escaped => escaped = true,
            b'"' if !escaped => return Some(i),
            _ => escaped = false,
        }
        i += 1;
    }
    None
}

/// Decoded character count of the raw JSON string body `raw` (escape sequences count once).
fn decoded_len(raw: &[u8]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < raw.len() {
        let b = raw[i];
        if b == b'\\' {
            i += if raw.get(i + 1) == Some(&b'u') { 6 } else { 2 };
            n += 1;
            continue;
        }
        // Count UTF-8 lead bytes only.
        if b & 0xC0 != 0x80 {
            n += 1;
        }
        i += 1;
    }
    n
}

/// `hay[start..start + len]`, clipped to char boundaries.
fn clip(hay: &str, start: usize, len: usize) -> &str {
    let end = hay.floor_char_boundary((start + len).min(hay.len()));
    hay.get(start..end).unwrap_or("")
}

/// All positions right after `pat` in `hay`.
fn find_all<'a>(hay: &'a str, pat: &'a str) -> impl Iterator<Item = usize> + 'a {
    hay.match_indices(pat).map(move |(i, _)| i + pat.len())
}

/// Decode the JSON string starting at the quote at `open`, truncated to `max` chars.
fn decode_at(hay: &str, open: usize, max: usize) -> Option<String> {
    let end = string_end(hay.as_bytes(), open)?;
    let s = serde_json::from_str::<String>(&hay[open..=end]).ok()?;
    Some(if s.chars().count() > max { s.chars().take(max).collect::<String>() + "..." } else { s })
}

/// Scan session text (snapshot tail, then journal tail) for usage and size findings.
/// Usage is deduplicated by message id so a message in both files counts once.
pub fn analyze(chunks: &[&str]) -> (Totals, Findings) {
    let mut totals = Totals::default();
    let mut seen_msgs: HashSet<String> = HashSet::new();
    let mut tool_names: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut seen_results: HashSet<String> = HashSet::new();
    let mut read_sizes: HashMap<String, Vec<usize>> = HashMap::new();
    let mut read_order: Vec<String> = Vec::new();
    let mut findings = Findings::default();
    let mut seen_pastes: HashSet<(usize, usize)> = HashSet::new();

    for text in chunks {
        let bytes = text.as_bytes();

        // Provider-call usage.
        for at in find_all(text, "\"token_usage\":{") {
            let obj_start = at - 1;
            let Some(rel_end) = text[obj_start..].find('}') else { continue };
            let Ok(u) = serde_json::from_str::<Usage>(&text[obj_start..=obj_start + rel_end]) else {
                continue;
            };
            let msg_id = text[..obj_start]
                .rfind("{\"id\":\"message_")
                .and_then(|p| extract_json_string(clip(text, p, 120), "id", false))
                .unwrap_or_else(|| format!("@{}", obj_start));
            if seen_msgs.insert(msg_id) {
                totals.add(u);
            }
        }

        // Tool calls: id -> (name, file_path).
        for at in find_all(text, "\"type\":\"tool_use\",\"id\":\"") {
            let open = at - 1;
            let Some(id_end) = string_end(bytes, open) else { continue };
            let id = text[open + 1..id_end].to_string();
            let window = clip(text, id_end, 800);
            let name = extract_json_string(window, "name", false).unwrap_or_default();
            let path = (name == "read").then(|| extract_json_string(window, "file_path", false)).flatten();
            tool_names.insert(id, (name, path));
        }

        // Tool results.
        for at in find_all(text, "\"type\":\"tool_result\",\"tool_use_id\":\"") {
            let open = at - 1;
            let Some(id_end) = string_end(bytes, open) else { continue };
            let id = text[open + 1..id_end].to_string();
            let rest = &text[id_end + 1..];
            let Some(content_rel) = rest.find("\"content\":\"").filter(|p| *p < 16) else { continue };
            let copen = id_end + 1 + content_rel + "\"content\":".len();
            let Some(cend) = string_end(bytes, copen) else { continue };
            if !seen_results.insert(id.clone()) {
                continue;
            }
            let est = estimate_tokens(decoded_len(&bytes[copen + 1..cend]));
            let (name, path) = tool_names.get(&id).cloned().unwrap_or_default();
            if est >= BIG_TOOL_TOKENS {
                findings.big_tool_outputs.push((if name.is_empty() { "tool".into() } else { name }, est));
            }
            if let Some(p) = path {
                if !read_sizes.contains_key(&p) {
                    read_order.push(p.clone());
                }
                read_sizes.entry(p).or_default().push(est);
            }
        }

        // User messages: pasted blobs and recent prompts.
        for at in find_all(text, "\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"") {
            let open = at - 1;
            let Some(end) = string_end(bytes, open) else { continue };
            let raw = &bytes[open + 1..end];
            if raw.starts_with(b"<system-reminder>") {
                continue;
            }
            let chars = decoded_len(raw);
            let est = estimate_tokens(chars);
            // Same message may be in both chunks: key on (size, first bytes hash-ish).
            let key = (chars, raw.iter().take(64).map(|b| *b as usize).sum::<usize>());
            if !seen_pastes.insert(key) {
                continue;
            }
            if est >= BIG_PASTE_TOKENS {
                findings.big_pastes.push(est);
            }
            if let Some(s) = decode_at(text, open, 400) {
                findings.recent_prompts.push(s);
            }
        }

        if let Some(at) = text.rfind("\"compaction\":{\"summary_text\":\"") {
            let open = at + "\"compaction\":{\"summary_text\":".len();
            if let Some(s) = decode_at(text, open, 6_000) {
                findings.compaction_summary = Some(s);
            }
        }
    }

    for p in read_order {
        let sizes = &read_sizes[&p];
        if sizes.len() > 1 {
            let repeat: usize = sizes.iter().skip(1).sum();
            findings.repeated_reads.push((p, sizes.len(), repeat));
        }
    }
    findings.repeated_reads.sort_by(|a, b| b.2.cmp(&a.2));
    findings.big_tool_outputs.sort_by(|a, b| b.1.cmp(&a.1));
    let n = findings.recent_prompts.len();
    findings.recent_prompts.drain(..n.saturating_sub(3));
    (totals, findings)
}

/// Journal file next to a session snapshot.
pub fn journal_path(json: &Path) -> PathBuf {
    let stem = json.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    json.with_file_name(format!("{stem}.journal.jsonl"))
}

/// Read and analyze the tails of a session snapshot and its journal (background thread only).
pub fn read_report(json: &Path) -> Option<SessionReport> {
    let (snap, len, truncated) = jconfig::read_tail(json, TAIL_JSON).unwrap_or_default();
    let journal = jconfig::read_tail(&journal_path(json), TAIL_JOURNAL).map(|t| t.0).unwrap_or_default();
    if snap.is_empty() && journal.is_empty() {
        return None;
    }
    let (totals, findings) = analyze(&[&snap, &journal]);
    let id = json.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let model = extract_json_string(&journal, "model", true).or_else(|| extract_json_string(&snap, "model", true));
    let provider_key = extract_json_string(&journal, "provider_key", true)
        .or_else(|| extract_json_string(&snap, "provider_key", true));
    Some(SessionReport { id, model, provider_key, totals, findings, truncated, file_len: len })
}

// ---------------------------------------------------------------------------------------------
// Pricing (jcode's own models.dev cache)
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

/// USD per million tokens for `model` from `~/.jcode/cache/models_dev_pricing.json`.
/// Prefers the first-party provider (anthropic / openai / google).
pub fn price_for(pricing: &Value, model: &str) -> Option<Price> {
    let providers = pricing.get("providers")?.as_object()?;
    let bare = model.rsplit(':').next().unwrap_or(model);
    let pick = |v: &Value| -> Option<Price> {
        let input = v.get("input_usd_per_mtok")?.as_f64()?;
        let output = v.get("output_usd_per_mtok")?.as_f64()?;
        let cache_read = v.get("cache_read_usd_per_mtok").and_then(Value::as_f64).unwrap_or(input);
        let cache_write = v.get("cache_write_usd_per_mtok").and_then(Value::as_f64).unwrap_or(input);
        Some(Price { input, output, cache_read, cache_write })
    };
    for first in ["anthropic", "openai", "google"] {
        if let Some(p) = providers.get(first).and_then(|m| m.get(bare)).and_then(pick) {
            return Some(p);
        }
    }
    providers.values().find_map(|m| m.get(bare).and_then(pick))
}

pub fn cost_usd(t: &Totals, p: &Price) -> f64 {
    (t.input as f64 * p.input
        + t.output as f64 * p.output
        + t.cache_read as f64 * p.cache_read
        + t.cache_write as f64 * p.cache_write)
        / 1_000_000.0
}

pub fn load_pricing() -> Option<Value> {
    let path = jconfig::jcode_home()?.join("cache").join("models_dev_pricing.json");
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

// ---------------------------------------------------------------------------------------------
// jcode status line
// ---------------------------------------------------------------------------------------------

/// Parse `3.1k`, `400k`, `1.0M`, `98323`.
fn parse_count(s: &str) -> Option<u64> {
    let (num, mult) = match s.chars().last()? {
        'k' | 'K' => (&s[..s.len() - 1], 1_000.0),
        'm' | 'M' => (&s[..s.len() - 1], 1_000_000.0),
        _ => (s, 1.0),
    };
    let v: f64 = num.parse().ok()?;
    (v >= 0.0).then(|| (v * mult).round() as u64)
}

/// Find jcode's `used/budget` context indicator (e.g. `98.3k/400k`, `3.1k/1.0M`) in a line.
/// The budget must carry a k/M suffix, which keeps dates and fractions out.
pub fn parse_status_usage(line: &str) -> Option<(u64, u64)> {
    let is_tok = |c: char| c.is_ascii_digit() || c == '.' || matches!(c, 'k' | 'K' | 'm' | 'M');
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    for (idx, &(pos, c)) in chars.iter().enumerate() {
        if c != '/' || idx == 0 {
            continue;
        }
        let mut s = idx;
        while s > 0 && is_tok(chars[s - 1].1) {
            s -= 1;
        }
        let mut e = idx + 1;
        while e < chars.len() && is_tok(chars[e].1) {
            e += 1;
        }
        let left = &line[chars.get(s).map_or(pos, |c| c.0)..pos];
        let right_end = chars.get(e).map_or(line.len(), |c| c.0);
        let right = &line[pos + 1..right_end];
        if !right.ends_with(['k', 'K', 'M']) || left.is_empty() || !left.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        if let (Some(u), Some(b)) = (parse_count(left), parse_count(right)) {
            if b >= 1_000 && u <= b * 2 {
                return Some((u, b));
            }
        }
    }
    None
}

/// Text meter `[#####-----]` for a 0..1 fraction.
pub fn text_meter(frac: f64, width: usize) -> String {
    let filled = ((frac.clamp(0.0, 1.0) * width as f64).round() as usize).min(width);
    format!("[{}{}]", "#".repeat(filled), "-".repeat(width - filled))
}

/// Instruction files jcode loads into every turn of a thread in `project`.
pub fn instruction_files(project: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(h) = home::home_dir() {
        out.push(h.join("AGENTS.md"));
    }
    if let Some(p) = project {
        out.push(p.join("AGENTS.md"));
        out.push(p.join("CLAUDE.md"));
    }
    out.into_iter().filter(|p| p.is_file()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SNAP: &str = r#"{"id":"session_x","messages":[{"id":"message_1","role":"user","content":[{"type":"text","text":"<system-reminder>\nctx</system-reminder>"}]},{"id":"message_2","role":"user","content":[{"type":"text","text":"fix the bug"}]},{"id":"message_3","role":"assistant","content":[{"type":"tool_use","id":"toolu_a","name":"read","input":{"file_path":"src\\main.rs"}},{"type":"tool_use","id":"toolu_b","name":"read","input":{"file_path":"src\\main.rs"}}],"token_usage":{"prompt_tokens":1000,"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":800,"cache_creation_input_tokens":100}},{"id":"message_4","role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"},{"type":"tool_result","tool_use_id":"toolu_b","content":"BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"}]}],"compaction":{"summary_text":"We fixed \"x\".","covers_up_to_turn":3}"#;
    const JOURNAL: &str = r#"{"meta":{"model":"claude-opus-5-5"},"append_messages":[{"id":"message_3","role":"assistant","content":[],"token_usage":{"prompt_tokens":1000,"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":800,"cache_creation_input_tokens":100}},{"id":"message_5","role":"assistant","content":[],"token_usage":{"prompt_tokens":2500,"input_tokens":200,"output_tokens":70,"cache_read_input_tokens":2000,"cache_creation_input_tokens":300}}]}"#;

    #[test]
    fn analyze_dedupes_usage_and_finds_repeats() {
        let (t, f) = analyze(&[SNAP, JOURNAL]);
        assert_eq!(t.calls, 2, "message_3 counted once across snapshot + journal");
        assert_eq!(t.input, 300);
        assert_eq!(t.output, 120);
        assert_eq!(t.cache_read, 2800);
        assert_eq!(t.cache_write, 400);
        assert_eq!(t.last.unwrap().context(), 2500);
        assert_eq!(t.peak_context, 2500);
        assert_eq!(f.repeated_reads, vec![("src\\main.rs".to_string(), 2, 11)]);
        assert_eq!(f.compaction_summary.as_deref(), Some("We fixed \"x\"."));
        assert_eq!(f.recent_prompts, vec!["fix the bug".to_string()]);
        assert!(f.big_tool_outputs.is_empty());
        let rate = t.cache_hit_rate().unwrap();
        assert!((rate - 2800.0 / 3500.0).abs() < 1e-9);
    }

    #[test]
    fn flags_big_tool_output_and_paste() {
        let big = "x".repeat(BIG_TOOL_TOKENS * 4 + 4);
        let paste = "p".repeat(BIG_PASTE_TOKENS * 4);
        let text = format!(
            r#"{{"type":"tool_use","id":"t1","name":"bash","input":{{}}}},{{"type":"tool_result","tool_use_id":"t1","content":"{big}"}},{{"id":"message_9","role":"user","content":[{{"type":"text","text":"{paste}"}}]}}"#
        );
        let (_, f) = analyze(&[&text]);
        assert_eq!(f.big_tool_outputs, vec![("bash".to_string(), BIG_TOOL_TOKENS + 1)]);
        assert_eq!(f.big_pastes, vec![BIG_PASTE_TOKENS]);
    }

    #[test]
    fn token_estimate_and_format() {
        assert_eq!(estimate_tokens(0), 0);
        assert_eq!(estimate_tokens(1), 1);
        assert_eq!(estimate_tokens(8), 2);
        assert_eq!(estimate_tokens(9), 3);
        assert_eq!(fmt_tokens(950), "950");
        assert_eq!(fmt_tokens(3_100), "3.1k");
        assert_eq!(fmt_tokens(400_000), "400k");
        assert_eq!(fmt_tokens(1_000_000), "1.0M");
        // Escapes decode to one char each.
        assert_eq!(decoded_len(br#"a\nb\u00e9"#), 4);
    }

    #[test]
    fn parses_jcode_status_line() {
        assert_eq!(parse_status_usage(" opus 5.5 | 3.1k/1.0M | medium"), Some((3_100, 1_000_000)));
        assert_eq!(parse_status_usage("ctx 98.3k/400k"), Some((98_300, 400_000)));
        assert_eq!(parse_status_usage("date 2026/11/30 and 1/2"), None);
        assert_eq!(parse_status_usage("path a/b/c"), None);
        assert_eq!(text_meter(0.25, 8), "[##------]");
    }

    #[test]
    fn pricing_lookup_prefers_first_party() {
        let v: Value = serde_json::from_str(
            r#"{"providers":{"zzz":{"claude-opus-5-5":{"input_usd_per_mtok":1.0,"output_usd_per_mtok":1.0}},"anthropic":{"claude-opus-5-5":{"input_usd_per_mtok":4.0,"output_usd_per_mtok":20.0,"cache_read_usd_per_mtok":0.2,"cache_write_usd_per_mtok":5.0}}}}"#,
        )
        .unwrap();
        let p = price_for(&v, "claude-oauth:claude-opus-5-5").unwrap();
        assert_eq!(p.input, 4.0);
        let t = Totals { input: 1_000_000, output: 100_000, cache_read: 1_000_000, cache_write: 0, ..Default::default() };
        assert!((cost_usd(&t, &p) - (4.0 + 2.0 + 0.2)).abs() < 1e-9);
        assert!(price_for(&v, "unknown-model").is_none());
    }
}
