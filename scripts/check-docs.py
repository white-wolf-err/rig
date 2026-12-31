#!/usr/bin/env python3
"""Verify rig documentation coverage, cross-links, internal anchors, and URL list.

Zero third-party dependencies (Python 3 stdlib only).
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOCS = ROOT / "docs"
URL_LIST = DOCS / "url-list.txt"
REDIRECTS = DOCS / "redirects.md"

CRATES = ("rig-core", "rig-exec", "rig-backends", "rig-tui")

RE_PUB_USE_BRACED = re.compile(r"pub\s+use\s+[^;]*\{([^}]+)\}\s*;")
RE_PUB_USE_SINGLE = re.compile(r"pub\s+use\s+[A-Za-z0-9_:]+::([A-Za-z_][A-Za-z0-9_]*)(?:\s+as\s+([A-Za-z_][A-Za-z0-9_]*))?\s*;")
RE_HEADING = re.compile(r"^(#{1,6})\s+(.+?)\s*$", re.MULTILINE)
RE_ENTRY_HEADING = re.compile(r"^###\s+`([A-Za-z_][A-Za-z0-9_]*)`\s*$", re.MULTILINE)
RE_LINK = re.compile(r"(?<!!)\[[^\]]*\]\(([^)]+)\)")
RE_INLINE_CODE = re.compile(r"`([A-Za-z_][A-Za-z0-9_]*)`")
RE_FENCE = re.compile(r"```.*?```", re.DOTALL)


def slugify(heading: str) -> str:
    """Approximate GitHub-flavored Markdown heading anchor slugification."""
    # Strip inline markdown links [text](url) -> text and backticks.
    text = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", heading)
    text = text.replace("`", "").strip().lower()
    # Keep ASCII letters, digits, spaces, hyphens, and underscores (GitHub keeps `_`).
    text = re.sub(r"[^a-z0-9 _-]", "", text)
    text = text.replace(" ", "-")
    text = re.sub(r"-+", "-", text).strip("-")
    return text


def parse_pub_exports(lib_rs: Path) -> set[str]:
    src = lib_rs.read_text(encoding="utf-8")
    exports: set[str] = set()
    for match in RE_PUB_USE_BRACED.finditer(src):
        body = match.group(1)
        for token in body.split(","):
            tok = token.strip()
            if not tok:
                continue
            if " as " in tok:
                tok = tok.split(" as ", 1)[1].strip()
            if tok and tok != "self":
                exports.add(tok)
    for match in RE_PUB_USE_SINGLE.finditer(src):
        exports.add(match.group(2) or match.group(1))
    return exports


def parse_ref_entries(ref_md: Path) -> dict[str, str]:
    text = ref_md.read_text(encoding="utf-8")
    matches = list(RE_ENTRY_HEADING.finditer(text))
    entries: dict[str, str] = {}
    for idx, m in enumerate(matches):
        name = m.group(1)
        start = m.end()
        end = matches[idx + 1].start() if idx + 1 < len(matches) else len(text)
        entries[name] = text[start:end]
    return entries


def collect_headings(md_path: Path) -> set[str]:
    raw = RE_FENCE.sub("", md_path.read_text(encoding="utf-8"))
    anchors: set[str] = set()
    counts: dict[str, int] = {}
    for m in RE_HEADING.finditer(raw):
        base = slugify(m.group(2))
        if not base:
            continue
        n = counts.get(base, 0)
        counts[base] = n + 1
        anchors.add(base if n == 0 else f"{base}-{n}")
    return anchors


def check_coverage_and_ref_links(errors: list[str]) -> dict[str, str]:
    export_to_ref: dict[str, str] = {}
    for crate in CRATES:
        lib_rs = ROOT / "crates" / crate / "src" / "lib.rs"
        ref_md = DOCS / "reference" / f"{crate}.md"
        if not ref_md.is_file():
            errors.append(f"missing reference file: {ref_md.relative_to(ROOT)}")
            continue
        exports = parse_pub_exports(lib_rs)
        entries = parse_ref_entries(ref_md)
        missing = sorted(exports - set(entries))
        stale = sorted(set(entries) - exports)
        for name in missing:
            errors.append(f"coverage: {crate} export `{name}` missing entry in {ref_md.relative_to(ROOT)}")
        for name in stale:
            errors.append(f"coverage: {ref_md.relative_to(ROOT)} has stale entry `{name}`")
        for name, body in entries.items():
            if "../learn/" not in body:
                errors.append(f"cross-link: {ref_md.relative_to(ROOT)} entry `{name}` lacks a link to ../learn/")
            export_to_ref.setdefault(name, f"docs/reference/{crate}.md#{slugify(name)}")

    # Config keys coverage against config_io.rs KNOWN_GENERAL / KNOWN_SEARCH.
    cfg_io = (ROOT / "crates" / "rig" / "src" / "config_io.rs").read_text(encoding="utf-8")
    cfg_doc = (DOCS / "reference" / "config.md").read_text(encoding="utf-8")
    for const_name in ("KNOWN_GENERAL", "KNOWN_SEARCH"):
        m = re.search(rf"const\s+{const_name}:\s*&\[&str\]\s*=\s*&\[(.*?)\];", cfg_io, re.DOTALL)
        if not m:
            errors.append(f"config coverage: could not find {const_name} in config_io.rs")
            continue
        for key in re.findall(r'"([a-z0-9_]+)"', m.group(1)):
            if f"`{key}`" not in cfg_doc:
                errors.append(f"config coverage: `{key}` ({const_name}) missing in docs/reference/config.md")

    # CLI subcommands coverage against cli.rs Commands & ConfigCommand enums.
    cli_rs = (ROOT / "crates" / "rig" / "src" / "cli.rs").read_text(encoding="utf-8")
    cli_doc = (DOCS / "reference" / "cli.md").read_text(encoding="utf-8")
    cmd_block = re.search(r"pub enum Commands\s*\{(.*?)\n\}", cli_rs, re.DOTALL)
    if cmd_block:
        for variant in re.findall(r"^\s{4}([A-Z][A-Za-z0-9]*)\s*(?:\{|\(|,)", cmd_block.group(1), re.MULTILINE):
            expected = (
                "__complete"
                if variant == "Complete"
                else "check-updates"
                if variant == "CheckUpdates"
                else "self-update"
                if variant == "SelfUpdate"
                else variant.lower()
            )
            if f"### `{expected}`" not in cli_doc:
                errors.append(f"cli coverage: subcommand `{expected}` missing heading in docs/reference/cli.md")
    cfg_cmd_block = re.search(r"pub enum ConfigCommand\s*\{(.*?)\n\}", cli_rs, re.DOTALL)
    if cfg_cmd_block:
        for variant in re.findall(r"^\s{4}([A-Z][A-Za-z0-9]*)\s*(?:\{|\(|,)", cfg_cmd_block.group(1), re.MULTILINE):
            expected = "aur-helper" if variant == "AurHelper" else variant.lower()
            if f"**`{expected}`**" not in cli_doc:
                errors.append(f"cli coverage: `rig config {expected}` missing in docs/reference/cli.md")

    return export_to_ref


def check_unlinked_export_mentions(export_to_ref: dict[str, str], errors: list[str]) -> None:
    targets = sorted(DOCS.glob("learn/*.md")) + sorted(DOCS.glob("guides/*.md"))
    for md in targets:
        raw = md.read_text(encoding="utf-8")
        # Remove fenced code blocks and markdown links before checking bare inline-code exports.
        stripped = RE_FENCE.sub("", raw)
        stripped = re.sub(r"\[`[^`]+`\]\([^)]+\)", "", stripped)
        for lineno, line in enumerate(stripped.splitlines(), 1):
            for m in RE_INLINE_CODE.finditer(line):
                tok = m.group(1)
                if tok in export_to_ref:
                    errors.append(
                        f"cross-link: {md.relative_to(ROOT)}:{lineno} mentions export `{tok}` without link to {export_to_ref[tok]}"
                    )


def check_internal_links(errors: list[str]) -> None:
    md_files = (
        sorted(DOCS.rglob("*.md"))
        + [ROOT / p for p in ("AGENTS.md", "GLOSSARY.md", "README.md") if (ROOT / p).is_file()]
    )
    anchor_cache: dict[Path, set[str]] = {p.resolve(): collect_headings(p) for p in md_files}
    for md in md_files:
        raw = RE_FENCE.sub("", md.read_text(encoding="utf-8"))
        for m in RE_LINK.finditer(raw):
            target = m.group(1).strip()
            if target.startswith(("http://", "https://", "mailto:", "file://", "conversation://")):
                continue
            if "#" in target:
                path_part, anchor = target.split("#", 1)
            else:
                path_part, anchor = target, ""
            dest = (md.parent / path_part).resolve() if path_part else md.resolve()
            if not dest.exists():
                errors.append(f"broken link: {md.relative_to(ROOT)} -> {target}")
                continue
            if anchor and dest.suffix == ".md":
                anchors = anchor_cache.setdefault(dest, collect_headings(dest))
                if anchor not in anchors:
                    errors.append(f"broken anchor: {md.relative_to(ROOT)} -> {target}")


def generate_url_list() -> list[str]:
    urls: list[str] = []
    for md in sorted(DOCS.rglob("*.md")):
        if md == REDIRECTS:
            continue
        rel = md.relative_to(DOCS).as_posix()
        urls.append(rel)
        for anchor in sorted(collect_headings(md)):
            urls.append(f"{rel}#{anchor}")
    return urls


def check_url_list(write: bool, errors: list[str]) -> None:
    current = generate_url_list()
    if write:
        URL_LIST.write_text("\n".join(current) + "\n", encoding="utf-8")
        return
    if not URL_LIST.is_file():
        errors.append("missing docs/url-list.txt (run: python3 scripts/check-docs.py --write-urls)")
        return
    committed = [line.strip() for line in URL_LIST.read_text(encoding="utf-8").splitlines() if line.strip()]
    removed = sorted(set(committed) - set(current))
    added = sorted(set(current) - set(committed))
    redirects_txt = REDIRECTS.read_text(encoding="utf-8") if REDIRECTS.is_file() else ""
    for url in removed:
        if url not in redirects_txt:
            errors.append(f"url removed without redirect in docs/redirects.md: {url}")
    if added:
        errors.append(
            f"docs/url-list.txt is out of date (+{len(added)} new URL(s); run: python3 scripts/check-docs.py --write-urls)"
        )


def main() -> int:
    parser = argparse.ArgumentParser(description="Validate rig docs coverage, links, and URL list.")
    parser.add_argument("--write-urls", action="store_true", help="Regenerate docs/url-list.txt")
    args = parser.parse_args()

    errors: list[str] = []
    export_to_ref = check_coverage_and_ref_links(errors)
    check_unlinked_export_mentions(export_to_ref, errors)
    check_internal_links(errors)
    check_url_list(args.write_urls, errors)

    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        print(f"\ncheck-docs: {len(errors)} error(s) found.", file=sys.stderr)
        return 1
    print("check-docs: all coverage, cross-link, anchor, and URL-list checks passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
