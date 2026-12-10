import json
import pathlib
import re
import subprocess
import sys

CHAR_LITERAL = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^\\'\n])'")
RAW_STRING = re.compile(r'(?:b|c)?r(#*)"')
IDENT_CHAR = re.compile(r"[A-Za-z0-9_]")


def line_of(text, index):
    return text.count("\n", 0, index) + 1


def skip_quoted(text, index, quote):
    index += 1
    while index < len(text):
        if text[index] == "\\":
            index += 2
            continue
        if text[index] == quote:
            return index + 1
        index += 1
    return index


def rust_comments(text):
    found = []
    index = 0
    while index < len(text):
        rest = text.startswith
        if rest("//", index) or rest("/*", index):
            found.append(line_of(text, index))
            end = text.find("\n", index) if rest("//", index) else text.find("*/", index)
            index = len(text) if end < 0 else end + 1
            continue
        if text[index] == '"':
            index = skip_quoted(text, index, '"')
            continue
        preceded_by_ident = index > 0 and IDENT_CHAR.match(text[index - 1])
        raw = None if preceded_by_ident else RAW_STRING.match(text, index)
        if raw:
            closing = '"' + raw.group(1)
            end = text.find(closing, raw.end())
            index = len(text) if end < 0 else end + len(closing)
            continue
        if text[index] == "'":
            literal = CHAR_LITERAL.match(text, index)
            index = literal.end() if literal else index + 1
            continue
        index += 1
    return found


def toml_comments(text):
    found = []
    index = 0
    while index < len(text):
        for fence in ('"""', "'''"):
            if text.startswith(fence, index):
                end = text.find(fence, index + 3)
                index = len(text) if end < 0 else end + 3
                break
        else:
            character = text[index]
            if character == "#":
                found.append(line_of(text, index))
                end = text.find("\n", index)
                index = len(text) if end < 0 else end + 1
            elif character == '"':
                index = skip_quoted(text, index, '"')
            elif character == "'":
                end = text.find("'", index + 1)
                index = len(text) if end < 0 else end + 1
            else:
                index += 1
    return found


def comments(path, text):
    suffix = pathlib.PurePath(path).suffix
    if suffix == ".rs":
        return rust_comments(text)
    if suffix == ".toml":
        return toml_comments(text)
    return []


def edited_text(tool, tool_input):
    path = pathlib.Path(tool_input["file_path"])
    if tool == "Write":
        return tool_input.get("content", "")
    current = path.read_text() if path.is_file() else ""
    edits = tool_input.get("edits") or [tool_input]
    for edit in edits:
        old, new = edit.get("old_string", ""), edit.get("new_string", "")
        current = current.replace(old, new) if edit.get("replace_all") else current.replace(old, new, 1)
    return current


def report(path, lines):
    joined = ", ".join(str(line) for line in lines)
    return f"{path}: comment on line {joined}; this project has no comments (.claude/rules/style.md)"


def check_hook():
    event = json.load(sys.stdin)
    tool_input = event.get("tool_input", {})
    path = tool_input.get("file_path", "")
    if not path or pathlib.PurePath(path).suffix not in (".rs", ".toml"):
        return 0
    lines = comments(path, edited_text(event.get("tool_name", ""), tool_input))
    if not lines:
        return 0
    print(report(path, lines), file=sys.stderr)
    return 2


def check_tree():
    listed = subprocess.run(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard", "*.rs", "*.toml"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.split()
    failures = [
        report(path, lines)
        for path in listed
        if pathlib.Path(path).is_file()
        for lines in [comments(path, pathlib.Path(path).read_text())]
        if lines
    ]
    for failure in failures:
        print(failure, file=sys.stderr)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(check_tree() if sys.argv[1:] == ["--all"] else check_hook())
