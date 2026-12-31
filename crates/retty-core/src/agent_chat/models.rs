//! Graphical model catalog discovery & background model/effort switching for Agent Chat.
//!
//! Eliminates popping up the interactive terminal `/model` picker across:
//! - Antigravity (`agy`): `agy models` (local/SSH) or RexFs `settings.json` + invisible VT `/model` probe;
//!   switches directly via `/model <slug>` and `/effort <level>`.
//! - Claude Code (`claude`): `~/.claude/settings.json` (`modelPicker.options`, `model`, `modelSettings`,
//!   `availableModels`) + built-in aliases; switches directly via `/model <id>` and `/effort <level>`.
//! - Codex (`codex`): `~/.codex/config.toml` (`model_catalog_json` / `models_cache.json`);
//!   switches invisibly in the background via live VT navigation on `/model`.
//! - Pi (`pi`) & Oh My Pi (`omp`): `~/.pi/agent/models.json` / `~/.omp/agent/models.yml` / `pi --list-models`;
//!   switches directly via `/model <provider/id>`.
//! - OpenCode (`opencode`): `~/.config/opencode/opencode.json` / `opencode models`;
//!   switches invisibly in the background via `/models` search + Enter.
//! - Hermes (`hermes`): `~/.hermes/config.yaml`; switches directly via `/model <id>` and `/reasoning <level>`.

use crate::agent_chat::{
    normalize_thinking_level, AgentKind, AgentModelCatalog, AgentModelEffortVariant,
    AgentModelOption,
};
use crate::state::host::{Backend, HostCommand};
use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const MODEL_CATALOG_TTL_SECS: u64 = 300;
const MODEL_CATALOG_EMPTY_TTL_SECS: u64 = 15;

static MODEL_CATALOG_CACHE: OnceLock<Mutex<HashMap<(String, AgentKind), (Instant, AgentModelCatalog)>>> =
    OnceLock::new();

fn catalog_cache() -> &'static Mutex<HashMap<(String, AgentKind), (Instant, AgentModelCatalog)>> {
    MODEL_CATALOG_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Strip ANSI CSI/OSC escape sequences and carriage-return spinner frames from CLI output.
pub(crate) fn strip_ansi_and_cr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for raw_line in raw.split('\n') {
        // Spinner output overwrites the same line via `\r`; keep the last non-empty segment.
        let seg = raw_line
            .rsplit('\r')
            .find(|s| !s.trim().is_empty())
            .unwrap_or("");
        let bytes = seg.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == 0x1b {
                i += 1;
                if i < bytes.len() && bytes[i] == b'[' {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                } else if i < bytes.len() && bytes[i] == b']' {
                    i += 1;
                    while i < bytes.len() && bytes[i] != 0x07 {
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                continue;
            }
            let ch = seg[i..].chars().next().unwrap_or('\0');
            if !ch.is_control() || ch == '\t' {
                out.push(ch);
            }
            i += ch.len_utf8();
        }
        out.push('\n');
    }
    out
}

fn effort_display_label(effort: &str) -> String {
    normalize_thinking_level(effort)
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            let mut chars = effort.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
}

fn effort_arg_slug(label_or_arg: &str) -> String {
    match label_or_arg.trim().to_ascii_lowercase().as_str() {
        "off" | "none" | "disabled" => "none".to_string(),
        "min" | "minimal" => "minimal".to_string(),
        "low" => "low".to_string(),
        "med" | "medium" => "medium".to_string(),
        "high" => "high".to_string(),
        "xhigh" | "extra high" | "extra-high" | "extra_high" => "xhigh".to_string(),
        "max" | "maximum" => "max".to_string(),
        "ultra" => "ultra".to_string(),
        other => other.to_string(),
    }
}

fn effort_sort_rank(effort: &str) -> u8 {
    match effort_arg_slug(effort).as_str() {
        "none" => 0,
        "minimal" => 1,
        "low" => 2,
        "medium" => 3,
        "high" => 4,
        "xhigh" => 5,
        "max" => 6,
        "ultra" => 7,
        _ => 8,
    }
}

fn standard_effort_variants(efforts: &[&str]) -> Vec<AgentModelEffortVariant> {
    efforts
        .iter()
        .map(|&e| AgentModelEffortVariant {
            label: effort_display_label(e),
            effort: effort_arg_slug(e),
            model_id: None,
        })
        .collect()
}

/// Split an Antigravity display label like `"Gemini Neon (XHigh)"` into `("Gemini Neon", Some("XHigh"))`.
/// Preserves non-effort parentheticals like `"Orchestrator (Neon)"` -> `("Orchestrator (Neon)", None)`.
fn split_agy_family_and_effort(label: &str) -> (String, Option<String>) {
    let trimmed = label.trim();
    if let Some(open) = trimmed.rfind('(') {
        if trimmed.ends_with(')') && open > 0 {
            let inner = trimmed[open + 1..trimmed.len() - 1].trim();
            if let Some(norm) = normalize_thinking_level(inner) {
                let family = trimmed[..open].trim();
                if !family.is_empty() {
                    return (family.to_string(), Some(norm.to_string()));
                }
            }
        }
    }
    (trimmed.to_string(), None)
}

fn agy_group_for_label(label: &str) -> Option<String> {
    let low = label.to_ascii_lowercase();
    if low.starts_with("orchestrator") {
        Some("Orchestrator".to_string())
    } else if low.starts_with("gemini") {
        Some("Gemini".to_string())
    } else if low.starts_with("claude") {
        Some("Claude".to_string())
    } else if low.starts_with("gpt") || low.starts_with("codex") {
        Some("OpenAI".to_string())
    } else {
        None
    }
}

/// Parse `agy models` stdout (`<slug>  <Display Label>`) into grouped family entries with effort chips.
pub fn parse_agy_models_output(raw: &str) -> Vec<AgentModelOption> {
    let cleaned = strip_ansi_and_cr(raw);
    let mut family_order: Vec<String> = Vec::new();
    let mut family_map: HashMap<String, AgentModelOption> = HashMap::new();

    for line in cleaned.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("Fetching ")
            || trimmed.starts_with("Usage:")
            || trimmed.starts_with("Error:")
            || trimmed.starts_with("Available ")
            || trimmed.starts_with("ID ")
            || trimmed.starts_with("---")
        {
            continue;
        }
        // `agy models` formats columns as `<id><2+ spaces><Display Name>` (or tab-separated).
        let (id, label) = if let Some((l, r)) = trimmed.split_once("  ") {
            let id = l.trim();
            let label = r.trim();
            if id.is_empty() || label.is_empty() || id.contains(' ') {
                continue;
            }
            (id.to_string(), label.to_string())
        } else if let Some((l, r)) = trimmed.split_once('\t') {
            let id = l.trim();
            let label = r.trim();
            if id.is_empty() || label.is_empty() || id.contains(' ') {
                continue;
            }
            (id.to_string(), label.to_string())
        } else {
            continue;
        };

        let (family, effort_opt) = split_agy_family_and_effort(&label);
        if let Some(eff_label) = effort_opt {
            let eff_arg = effort_arg_slug(&eff_label);
            let entry = family_map.entry(family.clone()).or_insert_with(|| {
                family_order.push(family.clone());
                AgentModelOption {
                    id: id.clone(),
                    label: family.clone(),
                    group: agy_group_for_label(&family),
                    description: None,
                    effort_variants: Vec::new(),
                    default_effort: Some(eff_arg.clone()),
                }
            });
            if !entry.effort_variants.iter().any(|v| v.effort == eff_arg) {
                entry.effort_variants.push(AgentModelEffortVariant {
                    label: eff_label,
                    effort: eff_arg,
                    model_id: Some(id),
                });
            }
        } else {
            // Standalone model (e.g. `Orchestrator (Neon)` / `Orchestrator (Carbon)` / custom model)
            if !family_map.contains_key(&family) {
                family_order.push(family.clone());
                family_map.insert(
                    family.clone(),
                    AgentModelOption {
                        id,
                        label: family.clone(),
                        group: agy_group_for_label(&family),
                        description: None,
                        effort_variants: Vec::new(),
                        default_effort: None,
                    },
                );
            }
        }
    }

    let mut out = Vec::with_capacity(family_order.len());
    for fam in family_order {
        if let Some(mut opt) = family_map.remove(&fam) {
            opt.effort_variants
                .sort_by_key(|v| effort_sort_rank(&v.effort));
            out.push(opt);
        }
    }
    out
}

/// Map well-known Antigravity display labels (e.g. from `settings.json` or live VT `/model` probe)
/// to unambiguous slugs without spaces.
fn known_agy_slug_for_label(label: &str) -> Option<&'static str> {
    match label.trim().to_ascii_lowercase().as_str() {
        "orchestrator (neon)" => Some("gemini-pro-orchestrator-neon"),
        "orchestrator (carbon)" => Some("gemini-pro-orchestrator"),
        "gemini neon (low)" => Some("gemini-4-neon-low"),
        "gemini neon (medium)" => Some("gemini-4-neon-medium"),
        "gemini neon (high)" => Some("gemini-4-neon-high"),
        "gemini neon (xhigh)" => Some("gemini-4-neon-xhigh"),
        "gemini carbon (low)" => Some("gemini-4-carbon-low"),
        "gemini carbon (medium)" => Some("gemini-4-carbon-medium"),
        "gemini carbon (high)" => Some("gemini-4-carbon-high"),
        "gemini helium (low)" => Some("gemini-helium-low"),
        "gemini helium (medium)" => Some("gemini-helium-medium"),
        "gemini helium (high)" => Some("gemini-helium-high"),
        "gemini helium (xhigh)" => Some("gemini-helium-xhigh"),
        "gemini hydrogen (low)" => Some("gemini-4-hydrogen-low"),
        "gemini hydrogen (medium)" => Some("gemini-4-hydrogen-medium"),
        "gemini hydrogen (high)" => Some("gemini-4-hydrogen-high"),
        "gemini hydrogen (xhigh)" => Some("gemini-4-hydrogen-xhigh"),
        "claude opus 5.5 (low)" => Some("claude-opus-5-5-low"),
        "claude opus 5.5 (medium)" => Some("claude-opus-5-5-medium"),
        "claude opus 5.5 (high)" => Some("claude-opus-5-5-high"),
        "claude sonnet 5.5 (low)" => Some("claude-sonnet-5-5-low"),
        "claude sonnet 5.5 (medium)" => Some("claude-sonnet-5-5-medium"),
        "claude sonnet 5.5 (high)" => Some("claude-sonnet-5-5-high"),
        _ => None,
    }
}

/// Build an Antigravity fallback catalog from `~/.gemini/antigravity-cli/settings.json` and/or
/// scraped live VT `/model` rows when `agy models` CLI cannot be invoked (e.g. RexFs-only mobile).
pub fn parse_agy_fallback_catalog(
    settings_json: Option<&str>,
    vt_screen_text: Option<&str>,
) -> (Option<String>, Vec<AgentModelOption>) {
    let mut current_model: Option<String> = None;
    let mut raw_pairs: Vec<(String, String)> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    fn push_agy_label(
        label: &str,
        raw_pairs: &mut Vec<(String, String)>,
        seen_ids: &mut HashSet<String>,
    ) {
        let t = label.trim();
        if t.is_empty() {
            return;
        }
        let (fam, eff) = split_agy_family_and_effort(t);
        if let Some(slug) = known_agy_slug_for_label(t) {
            if seen_ids.insert(slug.to_string()) {
                raw_pairs.push((slug.to_string(), t.to_string()));
            }
            if eff.is_some() {
                for candidate_eff in ["Low", "Medium", "High", "XHigh"] {
                    let full_lbl = format!("{fam} ({candidate_eff})");
                    if let Some(sib) = known_agy_slug_for_label(&full_lbl) {
                        if seen_ids.insert(sib.to_string()) {
                            raw_pairs.push((sib.to_string(), full_lbl));
                        }
                    }
                }
            }
            return;
        }
        let mut matched_family = false;
        for candidate_eff in ["High", "XHigh", "Medium", "Low"] {
            let full_lbl = format!("{t} ({candidate_eff})");
            if let Some(slug) = known_agy_slug_for_label(&full_lbl) {
                matched_family = true;
                if seen_ids.insert(slug.to_string()) {
                    raw_pairs.push((slug.to_string(), full_lbl));
                }
            }
        }
        if !matched_family && seen_ids.insert(t.to_string()) {
            raw_pairs.push((t.to_string(), t.to_string()));
        }
    }

    if let Some(raw_settings) = settings_json {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw_settings) {
            if let Some(m) = v.get("model").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                current_model = Some(m.to_string());
                push_agy_label(m, &mut raw_pairs, &mut seen_ids);
            }
            if let Some(orch) = v.get("orchestrator") {
                for key in ["planner", "executor"] {
                    if let Some(m) = orch.get(key).and_then(|x| x.as_str()) {
                        push_agy_label(m, &mut raw_pairs, &mut seen_ids);
                    }
                }
            }
        }
    }

    if let Some(vt) = vt_screen_text {
        for line in vt.lines() {
            let cleaned = line
                .trim()
                .trim_start_matches(['>', '›', '❯', '●', '○', '•', '✓', '✔', '*', '│', '┃', '║', ' '])
                .trim_end_matches(['│', '┃', '║', ' '])
                .trim();
            if cleaned.is_empty() {
                continue;
            }
            let head = cleaned
                .split("  ")
                .next()
                .unwrap_or(cleaned)
                .split(" · ")
                .next()
                .unwrap_or(cleaned)
                .trim();
            let low = head.to_ascii_lowercase();
            if (low.starts_with("gemini ")
                || low.starts_with("claude ")
                || low.starts_with("orchestrator"))
                && head.len() <= 48
            {
                if low == "orchestrator" {
                    push_agy_label("Orchestrator (Neon)", &mut raw_pairs, &mut seen_ids);
                    push_agy_label("Orchestrator (Carbon)", &mut raw_pairs, &mut seen_ids);
                } else {
                    push_agy_label(head, &mut raw_pairs, &mut seen_ids);
                }
            }
        }
    }

    // When we don't have a live VT probe (or it returned fewer than 4 entries), merge the standard
    // Antigravity families (deduped via `seen_ids`) so RexFs-only mobile users always see the full
    // model picker immediately without touching the PTY.
    if vt_screen_text.is_none() || raw_pairs.len() < 4 {
        for default_lbl in [
            "Gemini Neon (High)",
            "Gemini Carbon (Medium)",
            "Gemini Helium (High)",
            "Gemini Hydrogen (High)",
            "Orchestrator (Neon)",
            "Orchestrator (Carbon)",
            "Claude Opus 5.5 (High)",
            "Claude Sonnet 5.5 (High)",
        ] {
            push_agy_label(default_lbl, &mut raw_pairs, &mut seen_ids);
        }
    }

    let synthetic = raw_pairs
        .into_iter()
        .map(|(id, lbl)| format!("{id}  {lbl}"))
        .collect::<Vec<_>>()
        .join("\n");
    (current_model, parse_agy_models_output(&synthetic))
}

/// Parse `~/.claude/settings.json` into selectable Claude Code models + built-in aliases.
pub fn parse_claude_settings_models(raw_json: Option<&str>) -> (Option<String>, Vec<AgentModelOption>) {
    let mut current_model: Option<String> = None;
    let mut models: Vec<AgentModelOption> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if let Some(raw) = raw_json {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
            if let Some(m) = v.get("model").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                current_model = Some(m.to_string());
            }
            // 1. Explicit `modelPicker.options` (e.g. Magpie / enterprise gateways)
            if let Some(opts) = v
                .pointer("/modelPicker/options")
                .and_then(|x| x.as_array())
            {
                for item in opts {
                    let Some(id) = item.get("model").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    if !seen.insert(id.to_ascii_lowercase()) {
                        continue;
                    }
                    let label = item
                        .get("label")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(id)
                        .to_string();
                    let description = item
                        .get("description")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    models.push(AgentModelOption {
                        id: id.to_string(),
                        label,
                        group: Some("Configured".to_string()),
                        description,
                        effort_variants: Vec::new(),
                        default_effort: None,
                    });
                }
            }
            // 2. `availableModels` array if present
            if let Some(avail) = v.get("availableModels").and_then(|x| x.as_array()) {
                for item in avail {
                    let id = item
                        .as_str()
                        .or_else(|| item.get("id").and_then(|x| x.as_str()))
                        .or_else(|| item.get("model").and_then(|x| x.as_str()));
                    let Some(id) = id.filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    if !seen.insert(id.to_ascii_lowercase()) {
                        continue;
                    }
                    let label = item
                        .get("label")
                        .or_else(|| item.get("name"))
                        .and_then(|x| x.as_str())
                        .unwrap_or(id)
                        .to_string();
                    models.push(AgentModelOption {
                        id: id.to_string(),
                        label,
                        group: Some("Configured".to_string()),
                        description: None,
                        effort_variants: Vec::new(),
                        default_effort: None,
                    });
                }
            }
            // 3. Ensure active configured `model` is included
            if let Some(ref cur) = current_model {
                if seen.insert(cur.to_ascii_lowercase()) {
                    models.insert(
                        0,
                        AgentModelOption {
                            id: cur.clone(),
                            label: cur.clone(),
                            group: Some("Configured".to_string()),
                            description: Some("Current default".to_string()),
                            effort_variants: Vec::new(),
                            default_effort: None,
                        },
                    );
                }
            }
            // 4. `modelSettings` keys
            if let Some(ms) = v.get("modelSettings").and_then(|x| x.as_object()) {
                for id in ms.keys() {
                    if !id.is_empty() && seen.insert(id.to_ascii_lowercase()) {
                        models.push(AgentModelOption {
                            id: id.clone(),
                            label: id.clone(),
                            group: Some("Configured".to_string()),
                            description: None,
                            effort_variants: Vec::new(),
                            default_effort: None,
                        });
                    }
                }
            }
        }
    }

    // Standard Claude Code built-in aliases always accepted by `/model <alias>`
    for (id, label, desc) in [
        ("default", "Default", "Recommended Claude model"),
        ("sonnet", "Claude Sonnet", "Balanced speed & coding"),
        ("opus", "Claude Opus", "Deep reasoning & complex tasks"),
        ("haiku", "Claude Haiku", "Fast & lightweight"),
        ("opusplan", "Opus Plan", "Opus for planning, Sonnet for execution"),
    ] {
        if seen.insert(id.to_string()) {
            models.push(AgentModelOption {
                id: id.to_string(),
                label: label.to_string(),
                group: Some("Claude Aliases".to_string()),
                description: Some(desc.to_string()),
                effort_variants: Vec::new(),
                default_effort: None,
            });
        }
    }

    (current_model, models)
}

/// Extract `model` and `model_catalog_json` from `~/.codex/config.toml`.
pub fn parse_codex_config_toml(raw: &str) -> (Option<String>, Option<String>) {
    let mut model = None;
    let mut catalog_json = None;
    let mut in_section = false;
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') {
            in_section = true;
            continue;
        }
        if in_section {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let key = k.trim();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if val.is_empty() {
                continue;
            }
            match key {
                "model" => model = Some(val),
                "model_catalog_json" => catalog_json = Some(val),
                _ => {}
            }
        }
    }
    (model, catalog_json)
}

/// Parse Codex `model_catalog_json` or `~/.codex/models_cache.json`.
pub fn parse_codex_models_json(raw: &str, config_model: Option<&str>) -> Vec<AgentModelOption> {
    let mut models: Vec<AgentModelOption> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
        if let Some(arr) = v.get("models").and_then(|x| x.as_array()) {
            for item in arr {
                if item.get("visibility").and_then(|x| x.as_str()) == Some("hide") {
                    continue;
                }
                let Some(slug) = item.get("slug").and_then(|x| x.as_str()).filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if !seen.insert(slug.to_ascii_lowercase()) {
                    continue;
                }
                let label = item
                    .get("display_name")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(slug)
                    .to_string();
                let description = item
                    .get("description")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        let first = s.lines().next().unwrap_or(s).trim();
                        if first.chars().count() > 64 {
                            let mut short: String = first.chars().take(63).collect();
                            short.push('…');
                            short
                        } else {
                            first.to_string()
                        }
                    });
                let default_effort = item
                    .get("default_reasoning_level")
                    .and_then(|x| x.as_str())
                    .map(effort_arg_slug);
                let mut effort_variants = Vec::new();
                if let Some(levels) = item
                    .get("supported_reasoning_levels")
                    .and_then(|x| x.as_array())
                {
                    for lvl in levels {
                        if let Some(eff) = lvl.get("effort").and_then(|x| x.as_str()) {
                            let arg = effort_arg_slug(eff);
                            if !effort_variants.iter().any(|x: &AgentModelEffortVariant| x.effort == arg) {
                                effort_variants.push(AgentModelEffortVariant {
                                    label: effort_display_label(&arg),
                                    effort: arg,
                                    model_id: None,
                                });
                            }
                        }
                    }
                }
                models.push(AgentModelOption {
                    id: slug.to_string(),
                    label,
                    group: None,
                    description,
                    effort_variants,
                    default_effort,
                });
            }
        }
    }

    if let Some(cm) = config_model.filter(|s| !s.is_empty()) {
        if seen.insert(cm.to_ascii_lowercase()) {
            models.insert(
                0,
                AgentModelOption {
                    id: cm.to_string(),
                    label: cm.to_string(),
                    group: None,
                    description: Some("Configured in config.toml".to_string()),
                    effort_variants: standard_effort_variants(&["low", "medium", "high", "xhigh"]),
                    default_effort: Some("high".to_string()),
                },
            );
        }
    }

    models
}

/// Parse `~/.pi/agent/models.json`.
pub fn parse_pi_models_json(raw: &str) -> Vec<AgentModelOption> {
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
        return models;
    };
    let Some(providers) = v.get("providers").and_then(|x| x.as_object()) else {
        return models;
    };
    for (prov, pval) in providers {
        let Some(arr) = pval.get("models").and_then(|x| x.as_array()) else {
            continue;
        };
        for item in arr {
            let Some(mid) = item.get("id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) else {
                continue;
            };
            let full_id = if mid.starts_with(&format!("{prov}/")) {
                mid.to_string()
            } else {
                format!("{prov}/{mid}")
            };
            if !seen.insert(full_id.to_ascii_lowercase()) {
                continue;
            }
            let label = item
                .get("name")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(mid)
                .to_string();
            let ctx = item.get("contextWindow").and_then(|x| x.as_u64());
            let description = ctx.map(|c| {
                if c >= 1_000_000 {
                    format!("{}M ctx", c / 1_000_000)
                } else if c >= 1000 {
                    format!("{}K ctx", c / 1000)
                } else {
                    format!("{c} ctx")
                }
            });
            models.push(AgentModelOption {
                id: full_id,
                label,
                group: Some(prov.clone()),
                description,
                effort_variants: Vec::new(),
                default_effort: None,
            });
        }
    }
    models
}

/// Parse `~/.omp/agent/models.yml` (lightweight line-based YAML parser avoiding extra crate deps).
pub fn parse_omp_models_yml(raw: &str) -> Vec<AgentModelOption> {
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut in_providers = false;
    let mut cur_provider: Option<String> = None;
    let mut in_models = false;
    let mut cur_id: Option<String> = None;
    let mut cur_name: Option<String> = None;
    let mut cur_ctx: Option<u64> = None;
    let mut cur_efforts: Vec<String> = Vec::new();
    let mut in_efforts = false;

    let flush = |prov: &Option<String>,
                 id: &mut Option<String>,
                 name: &mut Option<String>,
                 ctx: &mut Option<u64>,
                 efforts: &mut Vec<String>,
                 seen: &mut HashSet<String>,
                 models: &mut Vec<AgentModelOption>| {
        if let (Some(p), Some(mid)) = (prov.as_deref(), id.take()) {
            let full_id = if mid.starts_with(&format!("{p}/")) {
                mid.clone()
            } else {
                format!("{p}/{mid}")
            };
            if seen.insert(full_id.to_ascii_lowercase()) {
                let label = name.take().unwrap_or(mid);
                let description = ctx.take().map(|c| {
                    if c >= 1_000_000 {
                        format!("{}M ctx", c / 1_000_000)
                    } else if c >= 1000 {
                        format!("{}K ctx", c / 1000)
                    } else {
                        format!("{c} ctx")
                    }
                });
                let effort_variants = efforts
                    .drain(..)
                    .map(|e| {
                        let arg = effort_arg_slug(&e);
                        AgentModelEffortVariant {
                            label: effort_display_label(&arg),
                            effort: arg,
                            model_id: None,
                        }
                    })
                    .collect();
                models.push(AgentModelOption {
                    id: full_id,
                    label,
                    group: Some(p.to_string()),
                    description,
                    effort_variants,
                    default_effort: None,
                });
            }
        }
        *name = None;
        *ctx = None;
        efforts.clear();
    };

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 {
            flush(
                &cur_provider,
                &mut cur_id,
                &mut cur_name,
                &mut cur_ctx,
                &mut cur_efforts,
                &mut seen,
                &mut models,
            );
            in_providers = trimmed == "providers:";
            cur_provider = None;
            in_models = false;
            in_efforts = false;
            continue;
        }
        if !in_providers {
            continue;
        }
        if indent == 2 && trimmed.ends_with(':') {
            flush(
                &cur_provider,
                &mut cur_id,
                &mut cur_name,
                &mut cur_ctx,
                &mut cur_efforts,
                &mut seen,
                &mut models,
            );
            cur_provider = Some(trimmed.trim_end_matches(':').trim().to_string());
            in_models = false;
            in_efforts = false;
            continue;
        }
        if indent == 4 && trimmed == "models:" {
            in_models = true;
            in_efforts = false;
            continue;
        }
        if !in_models {
            continue;
        }
        if indent == 6 && trimmed.starts_with("- ") {
            flush(
                &cur_provider,
                &mut cur_id,
                &mut cur_name,
                &mut cur_ctx,
                &mut cur_efforts,
                &mut seen,
                &mut models,
            );
            in_efforts = false;
            let rest = trimmed.trim_start_matches("- ").trim();
            if let Some((k, v)) = rest.split_once(':') {
                let val = v.trim().trim_matches('"').trim_matches('\'');
                match k.trim() {
                    "id" if !val.is_empty() => cur_id = Some(val.to_string()),
                    "name" if !val.is_empty() => cur_name = Some(val.to_string()),
                    "contextWindow" => cur_ctx = val.parse::<u64>().ok(),
                    _ => {}
                }
            }
            continue;
        }
        if indent >= 8 {
            if trimmed == "efforts:" {
                in_efforts = true;
                continue;
            }
            if in_efforts && trimmed.starts_with("- ") {
                let val = trimmed
                    .trim_start_matches("- ")
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'');
                if !val.is_empty() {
                    cur_efforts.push(val.to_string());
                }
                continue;
            }
            if indent == 8 {
                in_efforts = false;
                if let Some((k, v)) = trimmed.split_once(':') {
                    let val = v.trim().trim_matches('"').trim_matches('\'');
                    match k.trim() {
                        "id" if !val.is_empty() => cur_id = Some(val.to_string()),
                        "name" if !val.is_empty() => cur_name = Some(val.to_string()),
                        "contextWindow" => cur_ctx = val.parse::<u64>().ok(),
                        _ => {}
                    }
                }
            }
        }
    }
    flush(
        &cur_provider,
        &mut cur_id,
        &mut cur_name,
        &mut cur_ctx,
        &mut cur_efforts,
        &mut seen,
        &mut models,
    );
    models
}

/// Parse `~/.config/opencode/opencode.json` and/or `opencode models` output.
pub fn parse_opencode_models(
    config_json: Option<&str>,
    cli_output: Option<&str>,
) -> (Option<String>, Vec<AgentModelOption>) {
    let mut current_model = None;
    let mut models = Vec::new();
    let mut seen = HashSet::new();

    if let Some(raw) = config_json {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
            if let Some(m) = v.get("model").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                current_model = Some(m.to_string());
            }
            for section in ["provider", "providers"] {
                if let Some(provs) = v.get(section).and_then(|x| x.as_object()) {
                    for (prov, pval) in provs {
                        if let Some(mobj) = pval.get("models").and_then(|x| x.as_object()) {
                            for (mid, mval) in mobj {
                                let full_id = format!("{prov}/{mid}");
                                if !seen.insert(full_id.to_ascii_lowercase()) {
                                    continue;
                                }
                                let label = mval
                                    .get("name")
                                    .and_then(|x| x.as_str())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or(mid)
                                    .to_string();
                                models.push(AgentModelOption {
                                    id: full_id,
                                    label,
                                    group: Some(prov.clone()),
                                    description: None,
                                    effort_variants: Vec::new(),
                                    default_effort: None,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(out) = cli_output {
        for line in strip_ansi_and_cr(out).lines() {
            let t = line.trim();
            if t.is_empty() || t.contains(' ') || !t.contains('/') {
                continue;
            }
            if !seen.insert(t.to_ascii_lowercase()) {
                continue;
            }
            let (prov, rest) = t.split_once('/').unwrap_or(("opencode", t));
            models.push(AgentModelOption {
                id: t.to_string(),
                label: rest.to_string(),
                group: Some(prov.to_string()),
                description: None,
                effort_variants: Vec::new(),
                default_effort: None,
            });
        }
    }

    (current_model, models)
}

/// Parse `~/.hermes/config.yaml` for configured Hermes model(s).
pub fn parse_hermes_config_models(raw: &str) -> (Option<String>, Vec<AgentModelOption>) {
    let mut current_model = None;
    let mut models = Vec::new();
    let mut seen = HashSet::new();

    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = t.split_once(':') {
            let key = k.trim();
            let val = v.trim().trim_matches('"').trim_matches('\'');
            if val.is_empty() || val.starts_with('{') || val.starts_with('[') {
                continue;
            }
            if matches!(key, "default_model" | "model") && current_model.is_none() {
                current_model = Some(val.to_string());
            }
            if matches!(key, "default_model" | "model" | "fallback_model" | "vision_model")
                && seen.insert(val.to_ascii_lowercase())
            {
                models.push(AgentModelOption {
                    id: val.to_string(),
                    label: val.to_string(),
                    group: Some("Hermes".to_string()),
                    description: None,
                    effort_variants: Vec::new(),
                    default_effort: None,
                });
            }
        }
    }

    (current_model, models)
}

/// Read a small UTF-8 config file on `host_id` across local, RexFs WebSocket, or SSH transports.
async fn read_host_config_file(
    backend: &Arc<Backend>,
    host_id: &str,
    path: &str,
    max_bytes: usize,
) -> Option<String> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if backend.is_local_host(host_id) {
        let resolved = if let Some(rest) = path.strip_prefix("~/") {
            dirs::home_dir()?.join(rest)
        } else {
            std::path::PathBuf::from(path)
        };
        let bytes = tokio::task::spawn_blocking(move || std::fs::read(&resolved))
            .await
            .ok()?
            .ok()?;
        let take = bytes.len().min(max_bytes);
        return Some(String::from_utf8_lossy(&bytes[..take]).into_owned());
    }

    if let Some((base_url, sid, bid, true)) = backend.rex_fs_anchor(host_id) {
        if let Ok((size, _, bytes)) = backend
            .rex_fs
            .download_file(host_id, &base_url, &sid, &bid, path, max_bytes, false, None)
            .await
        {
            if size > 0 && !bytes.is_empty() {
                return Some(String::from_utf8_lossy(&bytes).into_owned());
            }
        }
        return None;
    }

    if backend.host_remote_os(host_id) == crate::shells::RemoteOs::Windows {
        let escaped = path.replace('\'', "''");
        let ps = format!(
            "$p = '{escaped}'; if ($p.StartsWith('~/')) {{ $p = Join-Path $HOME $p.Substring(2) }}; if (Test-Path -LiteralPath $p) {{ Get-Content -LiteralPath $p -Raw -Encoding UTF8 }}"
        );
        if let Ok((0, stdout)) = backend
            .exec_host_shell(host_id, &ps, &[], 6, max_bytes)
            .await
        {
            if !stdout.is_empty() {
                return Some(String::from_utf8_lossy(&stdout).into_owned());
            }
        }
    } else {
        let sh = r#"p="$1"; case "$p" in "~/"*) p="$HOME/${p#~/}" ;; esac; [ -f "$p" ] && head -c "$2" "$p""#;
        let max_s = max_bytes.to_string();
        if let Ok((0, stdout)) = backend
            .exec_host_shell(host_id, sh, &[path, &max_s], 6, max_bytes)
            .await
        {
            if !stdout.is_empty() {
                return Some(String::from_utf8_lossy(&stdout).into_owned());
            }
        }
    }

    // Fallback to RexFs when SSH failed or wasn't configured
    if let Some((base_url, sid, bid, _)) = backend.rex_fs_anchor(host_id) {
        if let Ok((size, _, bytes)) = backend
            .rex_fs
            .download_file(host_id, &base_url, &sid, &bid, path, max_bytes, false, None)
            .await
        {
            if size > 0 && !bytes.is_empty() {
                return Some(String::from_utf8_lossy(&bytes).into_owned());
            }
        }
    }
    None
}

/// Run a short read-only CLI query on `host_id` (only when local or SSH shell is available).
async fn run_host_cli_query(
    backend: &Arc<Backend>,
    host_id: &str,
    unix_cmd: &str,
    timeout_secs: u64,
) -> Option<String> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if backend.is_local_host(host_id) {
        let cmd_str = unix_cmd.to_string();
        let res = tokio::time::timeout(Duration::from_secs(timeout_secs), async move {
            #[cfg(windows)]
            let out = tokio::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", &cmd_str])
                .output()
                .await;
            #[cfg(not(windows))]
            let out = tokio::process::Command::new("/bin/sh")
                .args(["-c", &cmd_str])
                .output()
                .await;
            out
        })
        .await
        .ok()?
        .ok()?;
        if res.status.success() && !res.stdout.is_empty() {
            return Some(String::from_utf8_lossy(&res.stdout).into_owned());
        }
        return None;
    }

    // Skip SSH shell if host is Rex WebSocket-only
    if matches!(backend.rex_fs_anchor(host_id), Some((_, _, _, true))) {
        return None;
    }
    if let Ok((0, stdout)) = backend
        .exec_host_shell(host_id, unix_cmd, &[], timeout_secs, 256 * 1024)
        .await
    {
        if !stdout.is_empty() {
            return Some(String::from_utf8_lossy(&stdout).into_owned());
        }
    }
    None
}

/// Probe `agy`'s live `/model` TUI invisibly via `LiveTerminalState` (only when idle & RexFs-only)
/// and immediately dismiss it with `Esc`.
async fn probe_agy_models_via_vt(
    backend: &Arc<Backend>,
    host_id: &str,
    session_id: &str,
    block_id: &str,
) -> Option<String> {
    let busy = backend
        .snapshots()
        .into_iter()
        .find(|h| h.config.id == host_id)
        .and_then(|h| h.blocks.get(block_id).cloned())
        .is_some_and(|m| {
            m.top_status()
                .is_some_and(|s| matches!(s.state.as_str(), "working" | "blocked"))
        });
    if busy {
        return None;
    }

    let term = backend.ensure_terminal(host_id, session_id, block_id);
    let before = term.snapshot_frame().plain_text();
    if before.trim().is_empty() {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1_500) {
            tokio::time::sleep(Duration::from_millis(80)).await;
            if !term.snapshot_frame().plain_text().trim().is_empty() {
                break;
            }
        }
    }
    let before = term.snapshot_frame().plain_text();
    if before.trim().is_empty() {
        return None;
    }

    backend.send(HostCommand::WriteBlock {
        host_id: host_id.to_string(),
        session_id: session_id.to_string(),
        block_id: block_id.to_string(),
        text: "/model".to_string(),
    });
    tokio::time::sleep(Duration::from_millis(90)).await;
    backend.send(HostCommand::WriteBlock {
        host_id: host_id.to_string(),
        session_id: session_id.to_string(),
        block_id: block_id.to_string(),
        text: "\r".to_string(),
    });

    let mut captured: Option<String> = None;
    let poll_start = Instant::now();
    while poll_start.elapsed() < Duration::from_millis(2_200) {
        tokio::time::sleep(Duration::from_millis(90)).await;
        let cur = term.snapshot_frame().plain_text();
        if cur == before {
            continue;
        }
        let low = cur.to_ascii_lowercase();
        let has_picker = (low.contains("switch model") || low.contains("select model") || low.contains("esc"))
            && (low.contains("gemini") || low.contains("claude") || low.contains("orchestrator"));
        if has_picker {
            tokio::time::sleep(Duration::from_millis(120)).await;
            captured = Some(term.snapshot_frame().plain_text());
            break;
        }
    }

    // Always dismiss the picker cleanly with Esc
    backend.send(HostCommand::WriteBlock {
        host_id: host_id.to_string(),
        session_id: session_id.to_string(),
        block_id: block_id.to_string(),
        text: "\x1b".to_string(),
    });
    captured
}

/// Fetch (or return cached) graphical model catalog for `agent` on `host_id`.
pub async fn list_agent_models(
    backend: &Arc<Backend>,
    host_id: &str,
    session_id: &str,
    block_id: &str,
    agent: AgentKind,
    force_refresh: bool,
) -> Result<AgentModelCatalog> {
    let cache_key = (host_id.to_string(), agent);
    if !force_refresh {
        if let Ok(guard) = catalog_cache().lock() {
            if let Some((ts, cat)) = guard.get(&cache_key) {
                let ttl = if cat.models.is_empty() {
                    MODEL_CATALOG_EMPTY_TTL_SECS
                } else {
                    MODEL_CATALOG_TTL_SECS
                };
                if ts.elapsed() < Duration::from_secs(ttl) {
                    return Ok(cat.clone());
                }
            }
        }
    }

    let catalog = match agent {
        AgentKind::Agy => {
            let cli_cmd = "PATH=\"$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\" agy models 2>/dev/null";
            let cli_out = run_host_cli_query(backend, host_id, cli_cmd, 7).await;
            let mut current_model = None;
            let models = if let Some(ref raw) = cli_out {
                let parsed = parse_agy_models_output(raw);
                if !parsed.is_empty() {
                    if let Some(settings_raw) =
                        read_host_config_file(backend, host_id, "~/.gemini/antigravity-cli/settings.json", 64 * 1024).await
                    {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&settings_raw) {
                            current_model = v
                                .get("model")
                                .and_then(|x| x.as_str())
                                .filter(|s| !s.is_empty())
                                .map(String::from);
                        }
                    }
                    parsed
                } else {
                    let settings = read_host_config_file(
                        backend,
                        host_id,
                        "~/.gemini/antigravity-cli/settings.json",
                        64 * 1024,
                    )
                    .await;
                    let vt = if force_refresh {
                        probe_agy_models_via_vt(backend, host_id, session_id, block_id).await
                    } else {
                        None
                    };
                    let (cur, fb) =
                        parse_agy_fallback_catalog(settings.as_deref(), vt.as_deref());
                    current_model = cur;
                    fb
                }
            } else {
                let settings = read_host_config_file(
                    backend,
                    host_id,
                    "~/.gemini/antigravity-cli/settings.json",
                    64 * 1024,
                )
                .await;
                let vt = if force_refresh {
                    probe_agy_models_via_vt(backend, host_id, session_id, block_id).await
                } else {
                    None
                };
                let (cur, fb) = parse_agy_fallback_catalog(settings.as_deref(), vt.as_deref());
                current_model = cur;
                fb
            };
            AgentModelCatalog {
                agent,
                supports_direct_switch: true,
                current_model,
                models,
                effort_options: standard_effort_variants(&["low", "medium", "high", "xhigh"]),
            }
        }
        AgentKind::Claude => {
            let settings =
                read_host_config_file(backend, host_id, "~/.claude/settings.json", 256 * 1024).await;
            let (current_model, models) = parse_claude_settings_models(settings.as_deref());
            AgentModelCatalog {
                agent,
                supports_direct_switch: true,
                current_model,
                models,
                effort_options: standard_effort_variants(&["low", "medium", "high", "max"]),
            }
        }
        AgentKind::Codex => {
            let cfg_raw =
                read_host_config_file(backend, host_id, "~/.codex/config.toml", 64 * 1024).await;
            let (cfg_model, cfg_catalog_path) = cfg_raw
                .as_deref()
                .map(parse_codex_config_toml)
                .unwrap_or((None, None));
            let catalog_json = if let Some(ref p) = cfg_catalog_path {
                read_host_config_file(backend, host_id, p, 512 * 1024).await
            } else {
                None
            };
            let catalog_json = match catalog_json {
                Some(s) => Some(s),
                None => {
                    read_host_config_file(backend, host_id, "~/.codex/models_cache.json", 512 * 1024)
                        .await
                }
            };
            let models = catalog_json
                .as_deref()
                .map(|raw| parse_codex_models_json(raw, cfg_model.as_deref()))
                .unwrap_or_default();
            let effort_options = models
                .first()
                .filter(|m| !m.effort_variants.is_empty())
                .map(|m| m.effort_variants.clone())
                .unwrap_or_else(|| {
                    standard_effort_variants(&["low", "medium", "high", "xhigh", "max"])
                });
            AgentModelCatalog {
                agent,
                supports_direct_switch: true,
                current_model: cfg_model,
                models,
                effort_options,
            }
        }
        AgentKind::Omp => {
            let raw =
                read_host_config_file(backend, host_id, "~/.omp/agent/models.yml", 256 * 1024).await;
            let models = raw.as_deref().map(parse_omp_models_yml).unwrap_or_default();
            AgentModelCatalog {
                agent,
                supports_direct_switch: true,
                current_model: None,
                models,
                effort_options: Vec::new(),
            }
        }
        AgentKind::Pi => {
            let raw =
                read_host_config_file(backend, host_id, "~/.pi/agent/models.json", 256 * 1024).await;
            let models = raw.as_deref().map(parse_pi_models_json).unwrap_or_default();
            AgentModelCatalog {
                agent,
                supports_direct_switch: true,
                current_model: None,
                models,
                effort_options: Vec::new(),
            }
        }
        AgentKind::OpenCode => {
            let cfg_raw = read_host_config_file(
                backend,
                host_id,
                "~/.config/opencode/opencode.json",
                256 * 1024,
            )
            .await;
            let cli_out = run_host_cli_query(
                backend,
                host_id,
                "PATH=\"$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\" opencode models 2>/dev/null",
                6,
            )
            .await;
            let (current_model, models) =
                parse_opencode_models(cfg_raw.as_deref(), cli_out.as_deref());
            AgentModelCatalog {
                agent,
                supports_direct_switch: true,
                current_model,
                models,
                effort_options: Vec::new(),
            }
        }
        AgentKind::Hermes => {
            let raw =
                read_host_config_file(backend, host_id, "~/.hermes/config.yaml", 64 * 1024).await;
            let (current_model, models) = raw
                .as_deref()
                .map(parse_hermes_config_models)
                .unwrap_or((None, Vec::new()));
            AgentModelCatalog {
                agent,
                supports_direct_switch: true,
                current_model,
                models,
                effort_options: standard_effort_variants(&[
                    "none", "low", "medium", "high", "xhigh", "max",
                ]),
            }
        }
        AgentKind::Unknown => AgentModelCatalog::default(),
    };

    if let Ok(mut guard) = catalog_cache().lock() {
        guard.insert(cache_key, (Instant::now(), catalog.clone()));
    }
    Ok(catalog)
}

async fn send_slash_line(
    backend: &Arc<Backend>,
    host_id: &str,
    session_id: &str,
    block_id: &str,
    cmd: &str,
) {
    backend.send(HostCommand::WriteBlock {
        host_id: host_id.to_string(),
        session_id: session_id.to_string(),
        block_id: block_id.to_string(),
        text: cmd.trim().to_string(),
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    backend.send(HostCommand::WriteBlock {
        host_id: host_id.to_string(),
        session_id: session_id.to_string(),
        block_id: block_id.to_string(),
        text: "\r".to_string(),
    });
}

/// Find the row index of `needle` inside a Codex numbered/bulleted TUI picker (`› 1. ...` / `  2. ...`).
fn find_picker_row_indices(
    screen: &str,
    needles: &[String],
) -> Option<(usize, usize)> {
    let mut rows: Vec<(bool, String)> = Vec::new();
    for line in screen.lines() {
        let trimmed = line.trim();
        let is_selected = trimmed.starts_with('›')
            || trimmed.starts_with('❯')
            || trimmed.starts_with('>');
        let body = trimmed
            .trim_start_matches(['›', '❯', '>', '•', '●', '○', ' '])
            .trim();
        // Match numbered list rows (`1. ...`, `2. ...`) or effort rows (`Low ...`, `High ...`)
        let is_numbered = body
            .split_once('.')
            .is_some_and(|(num, rest)| !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) && !rest.trim().is_empty());
        let low = body.to_ascii_lowercase();
        let is_effort_row = matches!(
            low.split_whitespace().next().unwrap_or(""),
            "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra" | "none" | "off"
        );
        if is_numbered || is_selected || is_effort_row {
            rows.push((is_selected, low));
        }
    }
    if rows.is_empty() {
        return None;
    }
    let cur_idx = rows.iter().position(|(sel, _)| *sel).unwrap_or(0);
    let target_idx = needles.iter().find_map(|needle| {
        let n = needle.trim().to_ascii_lowercase();
        if n.is_empty() {
            return None;
        }
        rows.iter().position(|(_, txt)| txt.contains(&n))
    })?;
    Some((cur_idx, target_idx))
}

async fn drive_codex_model_switch(
    backend: &Arc<Backend>,
    host_id: &str,
    session_id: &str,
    block_id: &str,
    model_id: Option<&str>,
    model_label: Option<&str>,
    effort: Option<&str>,
) -> Result<()> {
    let term = backend.ensure_terminal(host_id, session_id, block_id);
    let before = term.snapshot_frame().plain_text();
    send_slash_line(backend, host_id, session_id, block_id, "/model").await;

    let mut needles = Vec::new();
    if let Some(id) = model_id.filter(|s| !s.is_empty()) {
        needles.push(id.to_string());
        if let Some(short) = id.rsplit('/').next() {
            if short != id {
                needles.push(short.to_string());
            }
        }
    }
    if let Some(lbl) = model_label.filter(|s| !s.is_empty()) {
        needles.push(lbl.to_string());
    }

    let start = Instant::now();
    let mut picked_model = false;
    while start.elapsed() < Duration::from_millis(2_500) {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let cur = term.snapshot_frame().plain_text();
        if cur == before {
            continue;
        }
        if let Some((cur_idx, target_idx)) = find_picker_row_indices(&cur, &needles) {
            let steps = target_idx as isize - cur_idx as isize;
            let seq = if steps >= 0 { "\x1b[B" } else { "\x1b[A" };
            for _ in 0..steps.unsigned_abs() {
                backend.send(HostCommand::WriteBlock {
                    host_id: host_id.to_string(),
                    session_id: session_id.to_string(),
                    block_id: block_id.to_string(),
                    text: seq.to_string(),
                });
                tokio::time::sleep(Duration::from_millis(35)).await;
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
            backend.send(HostCommand::WriteBlock {
                host_id: host_id.to_string(),
                session_id: session_id.to_string(),
                block_id: block_id.to_string(),
                text: "\r".to_string(),
            });
            picked_model = true;
            break;
        } else if needles.is_empty() && cur.to_ascii_lowercase().contains("select model") {
            // Effort-only change on current model: accept highlighted model row to reach effort sub-picker
            backend.send(HostCommand::WriteBlock {
                host_id: host_id.to_string(),
                session_id: session_id.to_string(),
                block_id: block_id.to_string(),
                text: "\r".to_string(),
            });
            picked_model = true;
            break;
        }
    }

    if !picked_model {
        backend.send(HostCommand::WriteBlock {
            host_id: host_id.to_string(),
            session_id: session_id.to_string(),
            block_id: block_id.to_string(),
            text: "\x1b".to_string(),
        });
        return Err(anyhow!("Codex /model picker did not match requested model"));
    }

    // Handle optional reasoning effort sub-picker
    let after_model = term.snapshot_frame().plain_text();
    let eff_start = Instant::now();
    while eff_start.elapsed() < Duration::from_millis(1_400) {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let cur = term.snapshot_frame().plain_text();
        if cur == after_model {
            continue;
        }
        let low = cur.to_ascii_lowercase();
        if low.contains("reasoning") || low.contains("effort") {
            if let Some(eff) = effort.filter(|s| !s.is_empty()) {
                let eff_needles = vec![effort_arg_slug(eff), effort_display_label(eff)];
                if let Some((cur_idx, target_idx)) = find_picker_row_indices(&cur, &eff_needles) {
                    let steps = target_idx as isize - cur_idx as isize;
                    let seq = if steps >= 0 { "\x1b[B" } else { "\x1b[A" };
                    for _ in 0..steps.unsigned_abs() {
                        backend.send(HostCommand::WriteBlock {
                            host_id: host_id.to_string(),
                            session_id: session_id.to_string(),
                            block_id: block_id.to_string(),
                            text: seq.to_string(),
                        });
                        tokio::time::sleep(Duration::from_millis(35)).await;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            backend.send(HostCommand::WriteBlock {
                host_id: host_id.to_string(),
                session_id: session_id.to_string(),
                block_id: block_id.to_string(),
                text: "\r".to_string(),
            });
            break;
        }
    }

    Ok(())
}

async fn drive_opencode_model_switch(
    backend: &Arc<Backend>,
    host_id: &str,
    session_id: &str,
    block_id: &str,
    model_id: &str,
) -> Result<()> {
    let term = backend.ensure_terminal(host_id, session_id, block_id);
    let before = term.snapshot_frame().plain_text();
    send_slash_line(backend, host_id, session_id, block_id, "/models").await;

    let start = Instant::now();
    let mut opened = false;
    while start.elapsed() < Duration::from_millis(2_200) {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let cur = term.snapshot_frame().plain_text();
        if cur != before && cur.to_ascii_lowercase().contains("select model") {
            opened = true;
            break;
        }
    }
    if !opened {
        backend.send(HostCommand::WriteBlock {
            host_id: host_id.to_string(),
            session_id: session_id.to_string(),
            block_id: block_id.to_string(),
            text: "\x1b".to_string(),
        });
        return Err(anyhow!("OpenCode /models dialog did not open"));
    }

    // OpenCode's model picker filters live by typing into the Search box and pressing Enter.
    let query = model_id.replace('/', " ");
    backend.send(HostCommand::WriteBlock {
        host_id: host_id.to_string(),
        session_id: session_id.to_string(),
        block_id: block_id.to_string(),
        text: query,
    });
    tokio::time::sleep(Duration::from_millis(220)).await;
    backend.send(HostCommand::WriteBlock {
        host_id: host_id.to_string(),
        session_id: session_id.to_string(),
        block_id: block_id.to_string(),
        text: "\r".to_string(),
    });
    Ok(())
}

/// Switch the active model and/or thinking/reasoning effort level graphically in the background
/// without popping up the inline interactive terminal.
#[allow(clippy::too_many_arguments)]
pub async fn switch_agent_model(
    backend: &Arc<Backend>,
    host_id: &str,
    session_id: &str,
    block_id: &str,
    agent: AgentKind,
    model_id: Option<&str>,
    model_label: Option<&str>,
    effort: Option<&str>,
) -> Result<()> {
    let mid = model_id.map(str::trim).filter(|s| !s.is_empty());
    let eff = effort.map(str::trim).filter(|s| !s.is_empty());
    if mid.is_none() && eff.is_none() {
        return Ok(());
    }

    match agent {
        AgentKind::Agy => {
            if let Some(m) = mid {
                let target = known_agy_slug_for_label(m).unwrap_or(m);
                send_slash_line(backend, host_id, session_id, block_id, &format!("/model {target}")).await;
                if let Some(e) = eff {
                    // Only send separate `/effort` when the slug doesn't already encode the effort.
                    let slug_eff = effort_arg_slug(e);
                    if !target.ends_with(&format!("-{slug_eff}")) {
                        tokio::time::sleep(Duration::from_millis(320)).await;
                        send_slash_line(backend, host_id, session_id, block_id, &format!("/effort {slug_eff}")).await;
                    }
                }
            } else if let Some(e) = eff {
                let slug_eff = effort_arg_slug(e);
                send_slash_line(backend, host_id, session_id, block_id, &format!("/effort {slug_eff}")).await;
            }
        }
        AgentKind::Claude => {
            if let Some(m) = mid {
                send_slash_line(backend, host_id, session_id, block_id, &format!("/model {m}")).await;
            }
            if let Some(e) = eff {
                if mid.is_some() {
                    tokio::time::sleep(Duration::from_millis(350)).await;
                }
                let slug_eff = effort_arg_slug(e);
                send_slash_line(backend, host_id, session_id, block_id, &format!("/effort {slug_eff}")).await;
            }
        }
        AgentKind::Hermes => {
            if let Some(m) = mid {
                send_slash_line(backend, host_id, session_id, block_id, &format!("/model {m}")).await;
            }
            if let Some(e) = eff {
                if mid.is_some() {
                    tokio::time::sleep(Duration::from_millis(350)).await;
                }
                let slug_eff = effort_arg_slug(e);
                send_slash_line(backend, host_id, session_id, block_id, &format!("/reasoning {slug_eff}")).await;
            }
        }
        AgentKind::Pi | AgentKind::Omp => {
            if let Some(m) = mid {
                send_slash_line(backend, host_id, session_id, block_id, &format!("/model {m}")).await;
            }
        }
        AgentKind::Codex => {
            drive_codex_model_switch(backend, host_id, session_id, block_id, mid, model_label, eff).await?;
        }
        AgentKind::OpenCode => {
            if let Some(m) = mid {
                drive_opencode_model_switch(backend, host_id, session_id, block_id, m).await?;
            }
        }
        AgentKind::Unknown => {
            if let Some(m) = mid {
                send_slash_line(backend, host_id, session_id, block_id, &format!("/model {m}")).await;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_models_into_families_and_effort_variants() {
        let sample = "\r⠋ Fetching available models...\rgemini-4-neon-high            Gemini Neon (High)\n\
gemini-4-neon-xhigh           Gemini Neon (XHigh)\n\
gemini-4-neon-medium          Gemini Neon (Medium)\n\
gemini-4-neon-low             Gemini Neon (Low)\n\
gemini-pro-orchestrator-neon  Orchestrator (Neon)\n\
gemini-pro-orchestrator       Orchestrator (Carbon)\n\
claude-opus-5-5-low           Claude Opus 5.5 (Low)\n\
claude-opus-5-5-high          Claude Opus 5.5 (High)\n";

        let models = parse_agy_models_output(sample);
        assert_eq!(models.len(), 4);
        assert_eq!(models[0].label, "Gemini Neon");
        assert_eq!(models[0].id, "gemini-4-neon-high");
        assert_eq!(models[0].effort_variants.len(), 4);
        assert_eq!(models[0].effort_variants[0].effort, "low");
        assert_eq!(
            models[0].effort_variants[3].model_id.as_deref(),
            Some("gemini-4-neon-xhigh")
        );
        assert_eq!(models[1].label, "Orchestrator (Neon)");
        assert_eq!(models[1].id, "gemini-pro-orchestrator-neon");
        assert!(models[1].effort_variants.is_empty());
        assert_eq!(models[2].label, "Orchestrator (Carbon)");
        assert_eq!(models[3].label, "Claude Opus 5.5");
        assert_eq!(models[3].effort_variants.len(), 2);
    }

    #[test]
    fn parses_claude_settings_and_aliases() {
        let raw = r#"{
            "model": "magpie-route/gv/qgenie-claude/claude-opus-5-5[1m]",
            "modelPicker": {
                "options": [
                    {"label": "GPT-6.3 Astra", "model": "magpie-route/codex/gpt-6.3-astra", "description": "via magpie"}
                ]
            }
        }"#;
        let (cur, models) = parse_claude_settings_models(Some(raw));
        assert_eq!(
            cur.as_deref(),
            Some("magpie-route/gv/qgenie-claude/claude-opus-5-5[1m]")
        );
        assert!(models.iter().any(|m| m.id == "magpie-route/codex/gpt-6.3-astra"));
        assert!(models.iter().any(|m| m.id == "sonnet"));
        assert!(models.iter().any(|m| m.id == "opus"));
    }

    #[test]
    fn parses_codex_config_and_catalog() {
        let cfg = "model = \"gpt-5.6-terra\"\nmodel_catalog_json = \"/tmp/custom.json\"\n[features]\nhooks = true\n";
        let (m, p) = parse_codex_config_toml(cfg);
        assert_eq!(m.as_deref(), Some("gpt-5.6-terra"));
        assert_eq!(p.as_deref(), Some("/tmp/custom.json"));

        let cat = r#"{"models":[
            {"slug":"hidden-one","display_name":"Hidden","visibility":"hide"},
            {"slug":"gpt-5.6-terra","display_name":"GPT-5.6-Terra","default_reasoning_level":"high","supported_reasoning_levels":[{"effort":"low"},{"effort":"high"},{"effort":"xhigh"}]}
        ]}"#;
        let models = parse_codex_models_json(cat, m.as_deref());
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gpt-5.6-terra");
        assert_eq!(models[0].effort_variants.len(), 3);
    }

    #[test]
    fn parses_omp_models_yml_and_pi_models_json() {
        let yml = "providers:\n  magpie:\n    models:\n      - contextWindow: 1000000\n        id: deepseek/v4\n        name: DeepSeek V4\n        thinking:\n          efforts:\n            - low\n            - high\n";
        let omp = parse_omp_models_yml(yml);
        assert_eq!(omp.len(), 1);
        assert_eq!(omp[0].id, "magpie/deepseek/v4");
        assert_eq!(omp[0].effort_variants.len(), 2);

        let pi_json = r#"{"providers":{"magpie":{"models":[{"id":"codex/gpt-6","name":"GPT-6","contextWindow":272000}]}}}"#;
        let pi = parse_pi_models_json(pi_json);
        assert_eq!(pi.len(), 1);
        assert_eq!(pi[0].id, "magpie/codex/gpt-6");
        assert_eq!(pi[0].description.as_deref(), Some("272K ctx"));
    }

    #[test]
    fn finds_codex_picker_row_indices() {
        let screen = "Select Model\n  1. gpt-5.6-terra\n› 2. gpt-5.6-luna\n  3. gpt-6.2-sol\n";
        let res = find_picker_row_indices(screen, &["gpt-6.2-sol".into()]);
        assert_eq!(res, Some((1, 2)));
    }
}
