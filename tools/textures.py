"""Writes docs/modding/textures.md from docs/modding/textures.json.

    python tools/textures.py          write the page
    python tools/textures.py --check  fail when the page is out of date

The list is hand-checked: every entry is added on purpose, by pull request, after a check in the game. It holds
facts about the game (hashes, what a texture is, roughly where, its size), never pixels or bulk lists.
"""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DATA = ROOT / "docs/modding/textures.json"
PAGE = ROOT / "docs/modding/textures.md"
LODS = ("near", "far", "very far")

HEAD = """# Known textures

<!-- Written by tools/textures.py from textures.json: edit that file, then run the tool. -->

World textures someone found and checked by hand, for
[`texture.replace`](reference.md) and F9 `tex replace`. Use the hash: it stays
the same when a game update renumbers the `path:index` ids. `tex name <hash>`
in the F9 console shows a hash's id in your game.

Only a few texture names are known. For a model's name, look the object up in
a public viewer such as [HexM](https://hexm.net): a model's textures sit in a
dictionary named after the model.

To add a texture, find it with `tex pick`, replace it to be sure, then add one
entry to `textures.json` and run `python tools/textures.py`. Add only what you
checked: no pictures, no thumbnails, no lists copied out of game files. Give a
name only when it is proven (it hashes to the hash); otherwise leave it out.

"""


def problems(textures):
    seen = set()
    for i, t in enumerate(textures):
        where = f"entry {i + 1} ({t.get('hash')})"
        if not re.fullmatch(r"0x[0-9a-f]{16}", t.get("hash") or ""):
            yield f"{where}: hash is 0x and 16 lower-case hex digits"
        if t.get("hash") in seen:
            yield f"{where}: listed twice"
        seen.add(t.get("hash"))
        if not t.get("what"):
            yield f"{where}: says what it is"
        if t.get("lod") not in LODS:
            yield f"{where}: lod is one of {', '.join(LODS)}"
        if not isinstance(t.get("tested"), bool):
            yield f"{where}: tested is true or false"
        at, size = t.get("at"), t.get("size")
        if at is not None and (len(at) != 3 or not all(isinstance(v, (int, float)) for v in at)):
            yield f"{where}: at is [x, y, z] or null"
        if size is not None and (len(size) != 2 or not all(isinstance(v, int) and v > 0 for v in size)):
            yield f"{where}: size is [width, height] or null"
        for f in t.get("far", []):
            if not re.fullmatch(r"0x[0-9a-f]{16}", f):
                yield f"{where}: far {f!r} is a hash"


def cell(text):
    return str(text).replace("|", "\\|") if text not in (None, "") else ""


def page(textures):
    lines = [HEAD.rstrip("\n"), "", "| Hash | What | Name | Model | LOD | Where | Size | Tested | Notes |",
             "|---|---|---|---|---|---|---|---|---|"]
    for t in textures:
        at = t.get("at")
        size = t.get("size")
        far = ", ".join(f"`{f}`" for f in t.get("far", []))
        note = cell(t.get("note"))
        if far:
            note = (note + " " if note else "") + f"Far textures: {far}."
        lines.append("| " + " | ".join([
            f"`{t['hash']}`",
            cell(t["what"]),
            f"`{t['name']}`" if t.get("name") else "",
            f"`{t['model']}`" if t.get("model") else "",
            t["lod"],
            ", ".join(f"{v:g}" for v in at) if at else "",
            f"{size[0]} × {size[1]}" if size else "",
            "yes" if t["tested"] else "no",
            note,
        ]) + " |")
    return "\n".join(lines) + "\n"


def main():
    textures = json.loads(DATA.read_text(encoding="utf-8"))["textures"]
    bad = list(problems(textures))
    for b in bad:
        print(f"textures.json: {b}")
    if bad:
        return 1
    text = page(textures)
    if "--check" in sys.argv:
        if not PAGE.exists() or PAGE.read_text(encoding="utf-8") != text:
            print("textures.md is out of date: run python tools/textures.py")
            return 1
        print(f"textures.md is up to date ({len(textures)} textures)")
        return 0
    PAGE.write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {PAGE.relative_to(ROOT)} ({len(textures)} textures)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
