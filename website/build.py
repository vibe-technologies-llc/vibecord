import hashlib
import html
import re
import shutil
import sys
from pathlib import Path

WEBSITE = Path(__file__).resolve().parent
README = WEBSITE.parent / "README.md"
CATEGORY = re.compile(r"^\*\*(.+)\*\*$")
ASSET = re.compile(r"{{asset:([^}]+)}}")
PLUGIN = re.compile(r"^- \*\*(.+?)\*\*(.*)$")


def render_inline(text):
    escaped = html.escape(text, quote=False)
    linked = re.sub(r"\[([^]]+)]\([^)]+\)", r"\1", escaped)
    coded = re.sub(r"`([^`]+)`", r"<code>\1</code>", linked)
    return re.sub(r"\*([^*]+)\*", r"\1", coded)


def read_categories(readme):
    section = readme.split("\n## Plugins\n", 1)[1].split("\n## ", 1)[0]
    categories = []
    for line in section.splitlines():
        if category := CATEGORY.match(line):
            categories.append((category[1], []))
        elif plugin := PLUGIN.match(line):
            categories[-1][1].append([plugin[1], plugin[2]])
        elif line.startswith("  ") and categories and categories[-1][1]:
            categories[-1][1][-1][1] += " " + line.strip()
    return categories


def render_plugin(name, rest):
    qualifier, _, description = rest.partition(":")
    description = description.strip()
    sentence = description[:1].upper() + description[1:]
    return f"<div><dt>{render_inline(name + qualifier)}</dt><dd>{render_inline(sentence)}</dd></div>"


def render_category(name, plugins):
    entries = "\n".join(render_plugin(*plugin) for plugin in plugins)
    return f'<div class="group"><h3>{render_inline(name)}</h3><dl>\n{entries}\n</dl></div>'


def versioned_address(asset):
    digest = hashlib.sha256((WEBSITE / "static" / asset[1]).read_bytes()).hexdigest()
    return f"/{asset[1]}?v={digest[:12]}"


def build(output):
    categories = read_categories(README.read_text())
    count = sum(len(plugins) for _, plugins in categories)
    page = (WEBSITE / "index.template.html").read_text()
    page = ASSET.sub(versioned_address, page)
    page = page.replace("{{count}}", str(count))
    page = page.replace("{{plugins}}", "\n".join(render_category(*category) for category in categories))

    shutil.copytree(WEBSITE / "static", output, dirs_exist_ok=True)
    (output / "index.html").write_text(page)
    print(f"{count} plugins in {len(categories)} categories")


build(Path(sys.argv[1]))
