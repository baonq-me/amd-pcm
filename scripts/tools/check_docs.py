#!/usr/bin/env python3
"""Check docs/ against its conventions (see docs/README.md#conventions).

  * guides are docs/NN-kebab-case.md (plus README.md), numbers unique
  * guide header: "# NN · Title", then a "**Type:** … · **Status:** … · **Area:** … · **Affects:** …"
    line; first section "## TL;DR", last section "## Related"
  * problem sections: '<a id="pNN"></a>' + "### PNN · Title", a "**Status:**" line, first subsection
    "#### TL;DR", last "#### Related"; IDs unique across all guides
  * reports are reports/YYYY-MM-DD-kebab-case-{plan|report}.html
  * assets are assets/pNN-kebab-case.svg (pNN = an existing problem) or assets/readme-*.svg|png
  * every relative link in docs/*.md, README.md, CHANGELOG.md and scripts/README.md resolves,
    including its #fragment (explicit <a id> anchors and GitHub heading slugs)

Exit status 1 if anything is wrong.
"""
import os, re, sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
DOCS = os.path.join(ROOT, "docs")
errors = []
err = lambda f, m: errors.append(f"{os.path.relpath(f, ROOT)}: {m}")


def strip_fences(lines):
    out, fence = [], False
    for l in lines:
        if l.startswith("```"):
            fence = not fence
            out.append("")
        else:
            out.append("" if fence else l)
    return out


def anchors(path):
    """Fragment targets GitHub generates for a Markdown file."""
    text = open(path, encoding="utf-8").read()
    found = set(re.findall(r'<a id="([^"]+)"></a>', text))
    seen = {}
    for l in strip_fences(text.splitlines()):
        m = re.match(r"#{1,6} (.+)", l)
        if not m:
            continue
        slug = re.sub(r"[^\w\- ]", "", m.group(1).strip().lower()).replace(" ", "-")
        n = seen.get(slug, 0)
        seen[slug] = n + 1
        found.add(slug if n == 0 else f"{slug}-{n}")
    return found


numbers, problems = {}, {}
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
    raw = open(path, encoding="utf-8").read().splitlines()
    lines = strip_fences(raw)
    if not raw or not re.fullmatch(rf"# {nn} · \S.*", raw[0]):
        err(path, f'first line must be "# {nn} · Title"')
    meta = next((l for l in raw[1:] if l.strip()), "")
    if not re.match(r"\*\*Type:\*\* (problem|guide|findings) · \*\*Status:\*\* .+ · \*\*Area:\*\* .+ · \*\*Affects:\*\* .+", meta):
        err(path, "second non-empty line must be the **Type:** · **Status:** · **Area:** · **Affects:** line")
    h2 = [l[3:].strip() for l in lines if l.startswith("## ")]
    if not h2 or h2[0] != "TL;DR":
        err(path, 'first section must be "## TL;DR"')
    if not h2 or h2[-1] != "Related":
        err(path, 'last section must be "## Related"')
    # problem sections
    for i, l in enumerate(lines):
        m = re.fullmatch(r"### P(\d\d) · \S.*", l)
        if not m:
            if re.match(r"### P\d", l):
                err(path, f'bad problem heading "{l}"')
            continue
        pid = m.group(1)
        if problems.get(pid):
            err(path, f"problem P{pid} already defined in {problems[pid]}")
        problems[pid] = name
        if i == 0 or lines[i - 1] != f'<a id="p{pid}"></a>':
            err(path, f'P{pid}: heading must follow <a id="p{pid}"></a>')
        nxt = next((x for x in lines[i + 1:] if x.strip()), "")
        if not nxt.startswith("**Status:** "):
            err(path, f"P{pid}: first line after the heading must be **Status:**")
        end = next((j for j in range(i + 1, len(lines)) if re.match(r"#{2,3} ", lines[j])), len(lines))
        h4 = [x[5:].strip() for x in lines[i + 1:end] if x.startswith("#### ")]
        if not h4 or h4[0] != "TL;DR" or h4[-1] != "Related":
            err(path, f"P{pid}: subsections must start with #### TL;DR and end with #### Related")

for name in sorted(os.listdir(os.path.join(DOCS, "reports"))):
    if not re.fullmatch(r"\d{4}-\d\d-\d\d-[a-z0-9]+(?:[-.][a-z0-9]+)*-(plan|report)\.html", name):
        err(os.path.join(DOCS, "reports", name), "report name must be YYYY-MM-DD-kebab-case-{plan|report}.html")

for name in sorted(os.listdir(os.path.join(DOCS, "assets"))):
    p = os.path.join(DOCS, "assets", name)
    m = re.fullmatch(r"p(\d\d)-[a-z0-9]+(?:-[a-z0-9]+)*\.svg", name)
    if m:
        if m.group(1) not in problems:
            err(p, f"asset for P{m.group(1)}, which no guide defines")
    elif not re.fullmatch(r"readme-[a-z0-9]+(?:-[a-z0-9]+)*\.(svg|png)", name):
        err(p, "asset name must be pNN-kebab-case.svg or readme-kebab-case.svg|png")

cache = {}
link_files = [os.path.join(DOCS, n) for n in os.listdir(DOCS) if n.endswith(".md")]
link_files += [os.path.join(ROOT, n) for n in ("README.md", "CHANGELOG.md", "scripts/README.md")]
for f in link_files:
    text = re.sub(r"```.*?```", "", open(f, encoding="utf-8").read(), flags=re.S)
    for m in re.finditer(r"\]\(([^)\s]*)\)", text):
        link = m.group(1)
        if re.match(r"[a-z]+:", link) or not link:
            continue
        target, _, frag = link.partition("#")
        tpath = os.path.normpath(os.path.join(os.path.dirname(f), target)) if target else f
        if not os.path.exists(tpath):
            err(f, f"broken link {link}")
            continue
        if frag and tpath.endswith(".md"):
            if tpath not in cache:
                cache[tpath] = anchors(tpath)
            if frag not in cache[tpath]:
                err(f, f"missing anchor {link}")

if errors:
    print("\n".join(errors))
    sys.exit(1)
print(f"docs ok: {len(numbers)} guides, {len(problems)} problems, conventions, links and anchors checked")
