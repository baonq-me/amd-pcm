#!/usr/bin/env python3
"""Check docs/ against its conventions (see docs/README.md#conventions).

  * Markdown files are NN-kebab-case.md (plus README.md), numbers unique
  * header: "# NN · Title", then a "**Type:** … · **Status:** … · **Area:** … · **Affects:** …" line
  * first section "## TL;DR", last section "## Related"
  * reports are reports/YYYY-MM-DD-kebab-case-{plan|report}.html
  * assets are assets/NN-kebab-case.svg (NN = an existing document) or assets/readme-*.svg|png
  * every relative link in docs/*.md, README.md, CHANGELOG.md and scripts/README.md resolves

Exit status 1 if anything is wrong.
"""
import os, re, sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
DOCS = os.path.join(ROOT, "docs")
errors = []
err = lambda f, m: errors.append(f"{os.path.relpath(f, ROOT)}: {m}")

numbers = {}
for name in sorted(os.listdir(DOCS)):
    path = os.path.join(DOCS, name)
    if os.path.isdir(path) or name == "README.md":
        continue
    m = re.fullmatch(r"(\d\d)-[a-z0-9]+(?:-[a-z0-9]+)*\.md", name)
    if not m:
        err(path, "file name must be NN-kebab-case.md")
        continue
    nn = m.group(1)
    if nn in numbers:
        err(path, f"number {nn} already used by {numbers[nn]}")
    numbers[nn] = name
    lines = open(path, encoding="utf-8").read().splitlines()
    if not lines or not re.fullmatch(rf"# {nn} · \S.*", lines[0]):
        err(path, f'first line must be "# {nn} · Title"')
    meta = next((l for l in lines[1:] if l.strip()), "")
    if not re.match(r"\*\*Type:\*\* (problem|guide|findings) · \*\*Status:\*\* .+ · \*\*Area:\*\* .+ · \*\*Affects:\*\* .+", meta):
        err(path, "second non-empty line must be the **Type:** · **Status:** · **Area:** · **Affects:** line")
    sections, fence = [], False
    for l in lines:
        if l.startswith("```"):
            fence = not fence
        elif not fence and l.startswith("## "):
            sections.append(l[3:].strip())
    if not sections or sections[0] != "TL;DR":
        err(path, 'first section must be "## TL;DR"')
    if not sections or sections[-1] != "Related":
        err(path, 'last section must be "## Related"')

for name in sorted(os.listdir(os.path.join(DOCS, "reports"))):
    if not re.fullmatch(r"\d{4}-\d\d-\d\d-[a-z0-9]+(?:[-.][a-z0-9]+)*-(plan|report)\.html", name):
        err(os.path.join(DOCS, "reports", name), "report name must be YYYY-MM-DD-kebab-case-{plan|report}.html")

for name in sorted(os.listdir(os.path.join(DOCS, "assets"))):
    p = os.path.join(DOCS, "assets", name)
    m = re.fullmatch(r"(\d\d)-[a-z0-9]+(?:-[a-z0-9]+)*\.svg", name)
    if m:
        if m.group(1) not in numbers:
            err(p, f"asset number {m.group(1)} has no document")
    elif not re.fullmatch(r"readme-[a-z0-9]+(?:-[a-z0-9]+)*\.(svg|png)", name):
        err(p, "asset name must be NN-kebab-case.svg or readme-kebab-case.svg|png")

link_files = [os.path.join(DOCS, n) for n in os.listdir(DOCS) if n.endswith(".md")]
link_files += [os.path.join(ROOT, n) for n in ("README.md", "CHANGELOG.md", "scripts/README.md")]
for f in link_files:
    text = re.sub(r"```.*?```", "", open(f, encoding="utf-8").read(), flags=re.S)
    for m in re.finditer(r"\]\(([^)\s#]+)(?:#[^)]*)?\)", text):
        target = m.group(1)
        if re.match(r"[a-z]+:", target):
            continue
        if not os.path.exists(os.path.normpath(os.path.join(os.path.dirname(f), target))):
            err(f, f"broken link {target}")

if errors:
    print("\n".join(errors))
    sys.exit(1)
print(f"docs ok: {len(numbers)} documents, conventions and links checked")
