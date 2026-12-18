//! Host-side discovery and incremental JSONL tailing across all Retty transports
//! (`local://`, `herdr-core` `machine.exec`, and `ssh://` via `russh` / OpenSSH).

use crate::agent_chat::model::{
    AgentConversationSnapshot, AgentKind, AgentSessionCandidate,
};
use crate::agent_chat::parser::parse_transcript;
use crate::state::host::Backend;
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const MAX_INITIAL_BYTES: usize = 1_500_000;
const MAX_CHUNK_BYTES: usize = 2_000_000;
const MAX_CACHED_BUFFER_BYTES: usize = 4_000_000;

/// In-memory incremental tail cache keyed by `(host_id, session_path)`.
#[derive(Default)]
pub struct TranscriptTailCache {
    entries: Mutex<HashMap<(String, String), CachedTranscript>>,
}

#[derive(Clone, Default)]
struct CachedTranscript {
    byte_offset: u64,
    buffer: String,
}

impl TranscriptTailCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear_for_host(&self, host_id: &str) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.retain(|(h, _), _| h != host_id);
        }
    }

    pub fn reset_path(&self, host_id: &str, session_path: &str) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.remove(&(host_id.to_string(), session_path.to_string()));
        }
    }
}

/// Discover Claude Code, Codex, and Antigravity (`agy`) transcript sessions on `host_id`,
/// disambiguating multiple concurrent sessions in the same directory using exact CWD,
/// pane title, and live terminal screen fingerprints.
pub async fn discover_host_sessions(
    backend: &Arc<Backend>,
    host_id: &str,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
) -> Result<Vec<AgentSessionCandidate>> {
    let cwd_arg = cwd.unwrap_or("");
    let hint_arg = match agent_hint {
        AgentKind::Unknown => "",
        other => other.as_str(),
    };
    let title_arg = pane_title.unwrap_or("");
    let fp_json = serde_json::to_string(screen_fingerprints).unwrap_or_else(|_| "[]".to_string());
    let (code, stdout) = backend
        .exec_host_shell(
            host_id,
            DISCOVER_SESSIONS_SH,
            &[cwd_arg, hint_arg, title_arg, &fp_json],
            12,
            512 * 1024,
        )
        .await?;
    if code != 0 && stdout.is_empty() {
        return Err(anyhow!("Session discovery failed on host (exit {code})"));
    }
    let text = String::from_utf8_lossy(&stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let list: Vec<AgentSessionCandidate> =
        serde_json::from_str(trimmed).with_context(|| {
            let preview: String = trimmed.chars().take(200).collect();
            format!("Failed to parse discovered sessions JSON: {preview}")
        })?;
    Ok(list)
}

#[derive(Deserialize)]
struct TailResponse {
    file_bytes: u64,
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    data_b64: String,
}

/// Incrementally tail `session_path` on `host_id` and parse into a normalized conversation snapshot.
pub async fn fetch_transcript_snapshot(
    backend: &Arc<Backend>,
    cache: &TranscriptTailCache,
    host_id: &str,
    session_id: &str,
    session_path: &str,
    agent: AgentKind,
    fallback_title: &str,
    is_working: bool,
    force_reload: bool,
) -> Result<AgentConversationSnapshot> {
    let key = (host_id.to_string(), session_path.to_string());
    let prev_offset = if force_reload {
        cache.reset_path(host_id, session_path);
        0
    } else {
        cache
            .entries
            .lock()
            .ok()
            .and_then(|g| g.get(&key).map(|c| c.byte_offset))
            .unwrap_or(0)
    };

    let offset_str = prev_offset.to_string();
    let max_init_str = MAX_INITIAL_BYTES.to_string();
    let max_chunk_str = MAX_CHUNK_BYTES.to_string();

    let (code, stdout) = backend
        .exec_host_shell(
            host_id,
            TAIL_TRANSCRIPT_SH,
            &[session_path, &offset_str, &max_init_str, &max_chunk_str],
            12,
            MAX_CHUNK_BYTES * 2,
        )
        .await?;
    if code != 0 {
        return Err(anyhow!("Transcript read failed (exit {code}) for {session_path}"));
    }

    let resp: TailResponse =
        serde_json::from_slice(&stdout).context("Failed to decode transcript tail response")?;

    let chunk_text = if resp.data_b64.is_empty() {
        String::new()
    } else {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(resp.data_b64.trim())
            .context("Failed to decode base64 transcript chunk")?;
        String::from_utf8_lossy(&bytes).into_owned()
    };

    let full_text = {
        let mut guard = cache
            .entries
            .lock()
            .map_err(|_| anyhow!("Transcript cache lock poisoned"))?;
        let entry = guard.entry(key).or_default();
        if resp.reset || prev_offset == 0 {
            entry.buffer = chunk_text;
        } else if !chunk_text.is_empty() {
            if !entry.buffer.is_empty() && !entry.buffer.ends_with('\n') {
                entry.buffer.push('\n');
            }
            entry.buffer.push_str(&chunk_text);
            // Keep memory bounded on ultra-long sessions by trimming oldest lines cleanly
            if entry.buffer.len() > MAX_CACHED_BUFFER_BYTES {
                let trim_at = entry.buffer.len() - MAX_CACHED_BUFFER_BYTES;
                if let Some(nl) = entry.buffer[trim_at..].find('\n') {
                    entry.buffer.drain(..trim_at + nl + 1);
                }
            }
        }
        entry.byte_offset = resp.file_bytes;
        entry.buffer.clone()
    };

    Ok(parse_transcript(
        agent,
        session_id,
        session_path,
        fallback_title,
        &full_text,
        resp.file_bytes,
        is_working,
    ))
}

/// Downscale raw image bytes to a crisp JPEG thumbnail for fast mobile carousel rendering.
pub fn encode_thumbnail_jpeg(raw_bytes: &[u8], max_dim: u32) -> Result<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(raw_bytes).context("Unsupported image format")?;
    let max_d = max_dim.clamp(64, 1024);
    let thumb = if img.width() > max_d || img.height() > max_d {
        img.thumbnail(max_d, max_d)
    } else {
        img
    };
    let (w, h) = (thumb.width(), thumb.height());
    let rgb = thumb.to_rgb8();
    let mut out = std::io::Cursor::new(Vec::new());
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 78);
    enc.encode_image(&rgb)
        .context("Failed to encode JPEG thumbnail")?;
    Ok((out.into_inner(), w, h))
}

/// POSIX shell wrapper invoking python3 to discover Claude Code, Codex, and Antigravity (`agy`) sessions.
/// Args: `$1 = cwd`, `$2 = agent_hint` (`claude` | `codex` | `agy` | `""`), `$3 = pane_title`, `$4 = screen_fingerprints_json`.
const DISCOVER_SESSIONS_SH: &str = r##"
python3 - "$1" "$2" "$3" "$4" <<'PYEOF'
import glob, json, os, sqlite3, sys
from urllib.parse import unquote

cwd_in = (sys.argv[1] or "").strip() if len(sys.argv) > 1 else ""
hint = (sys.argv[2] or "").strip().lower() if len(sys.argv) > 2 else ""
pane_title_in = (sys.argv[3] or "").strip() if len(sys.argv) > 3 else ""
fp_raw = (sys.argv[4] or "[]").strip() if len(sys.argv) > 4 else "[]"
try:
    fingerprints = [
        " ".join(str(x).split()).lower()
        for x in json.loads(fp_raw)
        if isinstance(x, str) and len(x.strip()) >= 6
    ][:12]
except Exception:
    fingerprints = []

home = os.path.expanduser("~")

def norm_path(p):
    if not p:
        return ""
    p = p.strip()
    if p.startswith("file://"):
        p = unquote(p[7:])
        if p.startswith("localhost/"):
            p = "/" + p[10:]
    if p.startswith("~/"):
        p = os.path.join(home, p[2:])
    return os.path.normpath(p).rstrip("/")

target_cwd = norm_path(cwd_in)

def cwd_match_rank(cand_cwd):
    c = norm_path(cand_cwd)
    if not target_cwd or not c:
        return 0
    if c == target_cwd:
        return 2  # exact match
    if target_cwd.startswith(c + "/") or c.startswith(target_cwd + "/"):
        return 1  # ancestor / child match
    return 0

def norm_title(s):
    if not s:
        return ""
    s = s.lstrip("✳✻✽✢•·▸▶❯> ")
    return " ".join(s.split()).lower()

target_title = norm_title(pane_title_in)

def clean_title(s, limit=64):
    if not s:
        return ""
    if "<USER_REQUEST>" in s:
        s = s.split("<USER_REQUEST>", 1)[1]
        if "</USER_REQUEST>" in s:
            s = s.split("</USER_REQUEST>", 1)[0]
    for line in s.splitlines():
        t = line.strip()
        if t and not t.startswith("<"):
            return (t[:limit-1] + "…") if len(t) > limit else t
    return ""

def extract_tail_plain_text(path, max_bytes=65536):
    """Read the tail of a JSONL transcript and decode JSON strings to plain normalized text
    so CJK characters, escaped quotes, and newlines match live terminal screen fingerprints."""
    try:
        sz = os.path.getsize(path)
        with open(path, "rb") as fh:
            if sz > max_bytes:
                fh.seek(sz - max_bytes)
                raw = fh.read(max_bytes)
                nl = raw.find(b"\n")
                if nl != -1:
                    raw = raw[nl + 1:]
            else:
                raw = fh.read()
        text = raw.decode("utf-8", errors="replace")
        chunks = []
        for line in text.splitlines():
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                obj = json.loads(line)
            except Exception:
                continue
            # Collect human-visible strings recursively (depth-limited)
            stack = [(obj, 0)]
            while stack:
                cur, depth = stack.pop()
                if depth > 4:
                    continue
                if isinstance(cur, str):
                    if 4 <= len(cur) <= 12000:
                        chunks.append(cur)
                elif isinstance(cur, dict):
                    for k, v in cur.items():
                        if k in ("encrypted_content", "signature", "raw_summary"):
                            continue
                        stack.append((v, depth + 1))
                elif isinstance(cur, list):
                    for item in cur[:30]:
                        stack.append((item, depth + 1))
        return " ".join(" ".join(chunks).split()).lower()
    except Exception:
        return ""

results = []
seen_paths = set()

# 1. Claude Code (~/.claude/projects/*/*.jsonl)
if not hint or hint == "claude":
    cfiles = glob.glob(os.path.join(home, ".claude", "projects", "*", "*.jsonl"))
    cfiles.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
    for f in cfiles[:40]:
        try:
            st = os.stat(f)
            if st.st_size == 0:
                continue
            title = ""
            fcwd = ""
            with open(f, "r", encoding="utf-8", errors="replace") as fh:
                for i, line in enumerate(fh):
                    if i > 60:
                        break
                    line = line.strip()
                    if not line.startswith("{"):
                        continue
                    try:
                        o = json.loads(line)
                    except Exception:
                        continue
                    if not fcwd and isinstance(o.get("cwd"), str) and o["cwd"]:
                        fcwd = o["cwd"]
                    t = o.get("type")
                    if t == "ai-title" and isinstance(o.get("aiTitle"), str) and o["aiTitle"].strip():
                        title = o["aiTitle"].strip()
                    elif t == "user" and not title and not o.get("isMeta") and not o.get("isSidechain"):
                        msg = o.get("message") or {}
                        c = msg.get("content")
                        if isinstance(c, str):
                            title = clean_title(c)
                        elif isinstance(c, list):
                            for b in c:
                                if isinstance(b, dict) and b.get("type") == "text":
                                    title = clean_title(b.get("text", ""))
                                    if title:
                                        break
            rank = cwd_match_rank(fcwd)
            if rank == 0 and target_cwd:
                enc = target_cwd.replace("/", "-").replace("_", "-").replace(".", "-")
                parent = os.path.basename(os.path.dirname(f))
                if parent == enc or parent == target_cwd.replace("/", "-"):
                    rank = 2
            sid = os.path.splitext(os.path.basename(f))[0]
            seen_paths.add(f)
            results.append({
                "id": sid,
                "agent": "claude",
                "path": f,
                "title": title or "Claude Code",
                "cwd": fcwd or None,
                "modified_ms": int(st.st_mtime * 1000),
                "file_bytes": st.st_size,
                "cwd_match": rank > 0,
                "_cwd_rank": rank,
            })
        except Exception:
            continue

# 2. Codex (~/.codex/sessions/*/*/*/*.jsonl)
if not hint or hint == "codex":
    xfiles = glob.glob(os.path.join(home, ".codex", "sessions", "*", "*", "*", "*.jsonl"))
    xfiles.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
    for f in xfiles[:35]:
        try:
            st = os.stat(f)
            if st.st_size == 0:
                continue
            title = ""
            fcwd = ""
            sid = os.path.splitext(os.path.basename(f))[0]
            with open(f, "r", encoding="utf-8", errors="replace") as fh:
                for i, line in enumerate(fh):
                    if i > 80:
                        break
                    line = line.strip()
                    if not line.startswith("{"):
                        continue
                    try:
                        o = json.loads(line)
                    except Exception:
                        continue
                    t = o.get("type")
                    p = o.get("payload") if isinstance(o.get("payload"), dict) else {}
                    if t == "session_meta":
                        if not fcwd and isinstance(p.get("cwd"), str):
                            fcwd = p["cwd"]
                        if isinstance(p.get("id"), str) and p["id"]:
                            sid = p["id"]
                    elif t == "event_msg" and p.get("type") == "user_message" and not title:
                        title = clean_title(p.get("message") or p.get("text") or "")
                    elif t == "response_item" and p.get("type") == "message" and p.get("role") == "user" and not title:
                        c = p.get("content")
                        if isinstance(c, list):
                            for b in c:
                                if isinstance(b, dict) and b.get("type") in ("input_text", "text"):
                                    cand = clean_title(b.get("text", ""))
                                    if cand and not cand.startswith("# AGENTS.md"):
                                        title = cand
                                        break
                    elif t == "message" and o.get("role") == "user" and not title:
                        c = o.get("content")
                        if isinstance(c, list):
                            for b in c:
                                if isinstance(b, dict) and isinstance(b.get("text"), str):
                                    cand = clean_title(b["text"])
                                    if cand:
                                        title = cand
                                        break
            rank = cwd_match_rank(fcwd)
            seen_paths.add(f)
            results.append({
                "id": sid,
                "agent": "codex",
                "path": f,
                "title": title or "Codex",
                "cwd": fcwd or None,
                "modified_ms": int(st.st_mtime * 1000),
                "file_bytes": st.st_size,
                "cwd_match": rank > 0,
                "_cwd_rank": rank,
            })
        except Exception:
            continue

# 3. Antigravity CLI (agy)
if not hint or hint == "agy":
    agy_roots = [
        os.path.join(home, ".gemini", "antigravity-cli"),
        os.path.join(home, ".gemini", "antigravity"),
    ]
    meta_by_id = {}
    for root in agy_roots:
        db = os.path.join(root, "conversation_summaries.db")
        if not os.path.isfile(db):
            continue
        try:
            con = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=2.0)
            cur = con.cursor()
            rows = cur.execute(
                "SELECT conversation_id, title, workspace_uris, parent_conversation_id "
                "FROM conversation_summaries ORDER BY last_modified_time DESC LIMIT 80"
            ).fetchall()
            con.close()
            for cid, t, uris_raw, parent in rows:
                if parent:
                    continue
                ws_list = []
                if isinstance(uris_raw, str) and uris_raw.strip().startswith("["):
                    try:
                        ws_list = json.loads(uris_raw)
                    except Exception:
                        pass
                meta_by_id[cid] = (t or "", ws_list)
        except Exception:
            pass

    afiles = []
    for root in agy_roots:
        afiles.extend(glob.glob(os.path.join(root, "brain", "*", ".system_generated", "logs", "transcript.jsonl")))
    afiles.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
    for f in afiles[:40]:
        if f in seen_paths:
            continue
        try:
            st = os.stat(f)
            if st.st_size == 0:
                continue
            brain_dir = os.path.dirname(os.path.dirname(os.path.dirname(f)))
            cid = os.path.basename(brain_dir)
            title, ws_list = meta_by_id.get(cid, ("", []))
            fcwd = ""
            best_rank = 0
            for u in ws_list:
                nu = norm_path(u)
                if not fcwd and nu:
                    fcwd = nu
                r = cwd_match_rank(nu)
                if r > best_rank:
                    best_rank = r
                    fcwd = nu
            if not title:
                with open(f, "r", encoding="utf-8", errors="replace") as fh:
                    for i, line in enumerate(fh):
                        if i > 20:
                            break
                        try:
                            o = json.loads(line)
                        except Exception:
                            continue
                        if o.get("type") == "USER_INPUT":
                            title = clean_title(o.get("content", ""))
                            if title:
                                break
            seen_paths.add(f)
            results.append({
                "id": cid,
                "agent": "agy",
                "path": f,
                "title": title or "Antigravity",
                "cwd": fcwd or None,
                "modified_ms": int(st.st_mtime * 1000),
                "file_bytes": st.st_size,
                "cwd_match": best_rank > 0,
                "_cwd_rank": best_rank,
            })
        except Exception:
            continue

# Pre-sort by (agent match, cwd_rank, mtime) so we inspect the most plausible 18 candidates
# against the pane's live terminal screen fingerprints + title.
results.sort(
    key=lambda r: (
        1 if (hint and r["agent"] == hint) else 0,
        r["_cwd_rank"],
        r["modified_ms"],
    ),
    reverse=True,
)

for idx, r in enumerate(results):
    score = 0
    if hint and r["agent"] == hint:
        score += 120
    if r["_cwd_rank"] == 2:
        score += 90
    elif r["_cwd_rank"] == 1:
        score += 30

    cand_title = norm_title(r["title"])
    if target_title and len(target_title) >= 4 and cand_title and len(cand_title) >= 4:
        if target_title == cand_title:
            score += 350
        elif target_title in cand_title or cand_title in target_title:
            score += 220

    # Score live terminal screen fingerprint overlap on top 18 plausible candidates
    if fingerprints and idx < 18:
        tail_text = extract_tail_plain_text(r["path"])
        if tail_text:
            hits = 0
            for fp in fingerprints:
                if fp in tail_text:
                    hits += 1
            if hits > 0:
                score += hits * 200
    r["_score"] = score

results.sort(key=lambda r: (r["_score"], r["modified_ms"]), reverse=True)

clean_out = []
for r in results[:15]:
    r.pop("_cwd_rank", None)
    r.pop("_score", None)
    clean_out.append(r)

print(json.dumps(clean_out, ensure_ascii=False))
PYEOF
"##;

/// Incremental line-aligned JSONL reader using Python 3.
/// Args: `$1 = path`, `$2 = byte_offset`, `$3 = max_initial_bytes`, `$4 = max_chunk_bytes`.
const TAIL_TRANSCRIPT_SH: &str = r##"
python3 - "$1" "$2" "$3" "$4" <<'PYEOF'
import base64, json, os, sys

path = os.path.expanduser(sys.argv[1])
offset = int(sys.argv[2])
max_init = int(sys.argv[3])
max_chunk = int(sys.argv[4])

if not os.path.isfile(path):
    sys.exit(2)

size = os.path.getsize(path)
reset = False
if offset > size:
    offset = 0
    reset = True

if offset == 0 and size > max_init:
    offset = size - max_init
    reset = True
    align_next_nl = True
else:
    align_next_nl = False

if offset >= size:
    print(json.dumps({"file_bytes": size, "reset": reset, "data_b64": ""}))
    sys.exit(0)

to_read = min(size - offset, max_chunk)
with open(path, "rb") as fh:
    fh.seek(offset)
    data = fh.read(to_read)

if align_next_nl:
    nl = data.find(b"\n")
    if nl != -1:
        offset += nl + 1
        data = data[nl + 1:]

# Avoid returning a torn trailing line while the agent is mid-flush
last_nl = data.rfind(b"\n")
if last_nl != -1:
    usable = data[:last_nl + 1]
    new_offset = offset + last_nl + 1
else:
    # Single line without trailing newline: only accept if it parses as complete JSON
    try:
        json.loads(data.decode("utf-8"))
        usable = data
        new_offset = offset + len(data)
    except Exception:
        usable = b""
        new_offset = offset

print(json.dumps({
    "file_bytes": new_offset,
    "reset": reset,
    "data_b64": base64.b64encode(usable).decode("ascii"),
}))
PYEOF
"##;
