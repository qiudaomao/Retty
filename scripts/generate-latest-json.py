#!/usr/bin/env python3
"""Generate a static `latest.json` release manifest for zero-API-rate-limit update checks.

The generated JSON is uploaded as a normal GitHub Release asset and served from:
  https://github.com/<owner>/<repo>/releases/latest/download/latest.json

It includes:
  - Top-level fields matching GitHub's `/releases/latest` payload (`tag_name`, `name`,
    `published_at`, `html_url`, `body`, `assets[].{name, browser_download_url, size}`).
  - A `history` array containing the latest N published non-draft releases in raw Markdown
    so Desktop, iOS, and Android can render Recent Updates without hitting `api.github.com`.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import urllib.error
import urllib.request
from typing import Any


def fetch_github_json(path: str, token: str | None) -> Any:
    url = f"https://api.github.com/{path.lstrip('/')}"
    if token:
        req = urllib.request.Request(
            url,
            headers={
                "Accept": "application/vnd.github+json",
                "X-GitHub-Api-Version": "2022-11-28",
                "User-Agent": "Retty-Release-Manifest-Generator",
                "Authorization": f"Bearer {token}",
            },
        )
        with urllib.request.urlopen(req, timeout=30) as resp:
            return json.loads(resp.read().decode("utf-8"))

    # Fallback to `gh api` when invoked locally with GitHub CLI authentication.
    proc = subprocess.run(
        ["gh", "api", path.lstrip("/")],
        check=True,
        capture_output=True,
        text=True,
    )
    return json.loads(proc.stdout)


def format_history_entry(rel: dict[str, Any]) -> dict[str, Any]:
    tag = (rel.get("tag_name") or "").strip()
    name = (rel.get("name") or "").strip() or tag
    return {
        "tag_name": tag,
        "name": name,
        "body": (rel.get("body") or "").strip(),
        "published_at": rel.get("published_at") or "",
        "html_url": rel.get("html_url") or "",
        "draft": False,
    }


def build_manifest(repo: str, tag: str, limit: int, token: str | None) -> dict[str, Any]:
    repo = repo.strip().strip("/")
    rel = fetch_github_json(f"repos/{repo}/releases/tags/{tag}", token)
    releases = fetch_github_json(f"repos/{repo}/releases?per_page={max(1, min(30, limit))}", token)

    assets = []
    for a in rel.get("assets") or []:
        name = (a.get("name") or "").strip()
        if not name or name.lower() == "latest.json":
            continue
        assets.append(
            {
                "name": name,
                "browser_download_url": a.get("browser_download_url") or "",
                "size": int(a.get("size") or 0),
            }
        )

    history = []
    seen_tags: set[str] = set()
    for item in releases if isinstance(releases, list) else []:
        if item.get("draft"):
            continue
        t = (item.get("tag_name") or "").strip()
        if not t or t in seen_tags:
            continue
        seen_tags.add(t)
        history.append(format_history_entry(item))
        if len(history) >= limit:
            break

    target_tag = (rel.get("tag_name") or tag).strip()
    if target_tag and target_tag not in seen_tags:
        history.insert(0, format_history_entry(rel))
        history = history[:limit]

    version = target_tag.lstrip("vV")
    return {
        "version": version,
        "tag_name": target_tag,
        "name": (rel.get("name") or "").strip() or target_tag,
        "published_at": rel.get("published_at") or "",
        "html_url": rel.get("html_url") or f"https://github.com/{repo}/releases/tag/{target_tag}",
        "body": (rel.get("body") or "").strip(),
        "draft": False,
        "assets": assets,
        "history": history,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate static latest.json release manifest")
    parser.add_argument("--repo", required=True, help="GitHub repo (owner/repo)")
    parser.add_argument("--tag", required=True, help="Release tag (e.g. v0.1.31)")
    parser.add_argument("--out", required=True, help="Output file path (e.g. dist/latest.json)")
    parser.add_argument("--limit", type=int, default=12, help="Number of history entries (default: 12)")
    args = parser.parse_args()

    token = (
        os.environ.get("GH_TOKEN")
        or os.environ.get("GITHUB_TOKEN")
        or os.environ.get("RETTY_GITHUB_TOKEN")
        or None
    )
    if token:
        token = token.strip() or None

    manifest = build_manifest(args.repo, args.tag, args.limit, token)
    out_dir = os.path.dirname(os.path.abspath(args.out))
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(manifest, f, ensure_ascii=False, indent=2)
        f.write("\n")
    print(
        f"Wrote {args.out}: tag={manifest['tag_name']}, "
        f"assets={len(manifest['assets'])}, history={len(manifest['history'])}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
