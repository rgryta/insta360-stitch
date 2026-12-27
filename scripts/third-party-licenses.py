"""Writes LICENSE-THIRD-PARTY.txt: the licences of all the crates in the binary packages (CLI, wheels, npm, jar, AAR).
LICENSE-THIRD-PARTY-VIEWER.txt is the same for the viewer.

Usage (from the repository root): python3 scripts/third-party-licenses.py
It needs cargo and no Python packages. It stops for a licence that is not in KNOWN: read that licence, then add it.
"""

import html
import json
import re
import subprocess
from pathlib import Path

VIEWER = "insta360-stitch-viewer"
KNOWN = {"MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "0BSD", "ISC", "Zlib", "Unicode-3.0", "IJG", "CC0-1.0", "Unlicense"}
KNOWN |= {"BSL-1.0", "OFL-1.1", "Ubuntu-font-1.0"}  # The viewer: the clipboard of Windows, and the fonts
FILE = re.compile(r"(licen[cs]e|copying|copyright|notice|unlicense)", re.IGNORECASE)
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the Software without restriction, including without limitation the
rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit
persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE
WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""


def known(expression: str) -> bool:
    """Each part of an AND has a licence of KNOWN."""
    parts = re.sub(r"[()]", "", expression).split(" AND ")
    return all(any(name.strip() in KNOWN for name in re.split(r" OR |/", part)) for part in parts)


assert known("(MIT OR Apache-2.0) AND IJG") and known("Unlicense/MIT") and known("LGPL-2.1-or-later OR MIT")
assert not known("MIT AND GPL-3.0") and not known("GPL-3.0") and not known("")


def crates(viewer: bool) -> list[dict]:
    """The crates that the viewer or all the other members link, for all platforms. Not the ones of the tests and the build scripts."""
    command = ["cargo", "metadata", "--locked", "--format-version", "1"]
    data = json.loads(subprocess.run(command, check=True, stdout=subprocess.PIPE).stdout)
    packages = {p["id"]: p for p in data["packages"]}
    nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
    members = [i for i in data["workspace_members"] if (packages[i]["name"] == VIEWER) == viewer]
    found, todo = set(), members
    while todo:
        crate = todo.pop()
        if crate not in found:
            found.add(crate)
            todo += [d["pkg"] for d in nodes[crate]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    linked = [packages[i] for i in found if packages[i]["source"]]
    return sorted(linked, key=lambda p: (p["name"], p["version"]))


def without_file(crate: dict) -> str:
    """The text for a crate that has no licence file."""
    authors = ", ".join(crate["authors"]) or f"the authors of {crate['name']}"
    if "MIT" in re.split(r"\W+", crate["license"]):
        return f"Copyright (c) {authors}\n\n{MIT}"
    if "Apache-2.0" in crate["license"]:
        return f"Copyright {authors}\n\nThe text of the Apache License, Version 2.0 is in LICENSE-APACHE."
    if crate["license"] == "BSL-1.0":
        return f"Copyright {authors}\n\nThe Boost Software License 1.0. It asks for its text with source code only."
    raise SystemExit(f"{crate['name']} has no licence file, and there is no text for {crate['license']}")


def standard_library() -> list[str]:
    """The notices of the Rust standard library: the text about its own files, then the texts of the crates in it."""
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], check=True, stdout=subprocess.PIPE, text=True).stdout
    page = Path(sysroot.strip(), "share/doc/rust/COPYRIGHT-library.html").read_text(encoding="utf-8")
    own, crates_in_it = page.split('id="in-tree-files">')[1].split('id="out-of-tree-dependencies">')
    own = [line.strip() for line in html.unescape(re.sub("<[^>]*>", "", own)).splitlines() if line.strip()]
    others = re.findall("<pre>(.*?)</pre>", crates_in_it, re.DOTALL)
    names = re.findall(r"<h3>\W*(.*?)</h3>.*?<b>License:</b> (.*?)</p>", crates_in_it, re.DOTALL)
    assert others and names, "COPYRIGHT-library.html has a new form"
    own += ["Crates that the build of the library uses:", *(f"{name}: {license}" for name, license in names)]
    return ["\n".join(["The Rust Standard Library", *own]), *map(html.unescape, others)]


def write(out: Path, viewer: bool) -> None:
    texts: dict[str, tuple[int, str]] = {}  # The words of a text -> its number and the text
    lines = []

    def number(text: str) -> int:
        return texts.setdefault(" ".join(text.split()), (len(texts) + 1, text.strip()))[0]

    numbers = ", ".join(str(n) for n in sorted({number(text) for text in [MIT, *standard_library()]}))
    lines.append(f"Rust standard library (https://github.com/rust-lang/rust): MIT OR Apache-2.0. Texts: {numbers}")
    for crate in crates(viewer):
        name = f"{crate['name']} {crate['version']}"
        if not known(crate["license"] or ""):
            raise SystemExit(f"{name} has the licence {crate['license']}: read it, then add it to KNOWN in {__file__}")
        folder = Path(crate["manifest_path"]).parent
        files = sorted(f for f in folder.iterdir() if f.is_file() and FILE.match(f.name))
        found = [f.read_text(encoding="utf-8", errors="replace") for f in files] or [without_file(crate)]
        # Each font of egui has its own licence.
        found += [f.read_text(encoding="utf-8") for f in sorted(folder.glob("fonts/*.txt"))]
        numbers = ", ".join(str(n) for n in sorted({number(text) for text in found}))
        lines.append(f"{name} ({crate['repository'] or 'no repository'}): {crate['license']}. Texts: {numbers}")
    program = VIEWER if viewer else "insta360-stitch"
    head = f"The binary packages of {program} contain these Rust crates. The numbers are the texts below.\n"
    rule = "=" * 100
    bodies = [f"{rule}\nText {n}\n{rule}\n\n{text}\n" for n, text in texts.values()]
    out.write_text("\n".join([head, *lines, "", *bodies]), encoding="utf-8", newline="\n")
    print(f"{out}: {len(lines)} crates, {len(bodies)} texts, {out.stat().st_size} bytes")


if __name__ == "__main__":
    write(Path("LICENSE-THIRD-PARTY.txt"), viewer=False)
    write(Path("LICENSE-THIRD-PARTY-VIEWER.txt"), viewer=True)
