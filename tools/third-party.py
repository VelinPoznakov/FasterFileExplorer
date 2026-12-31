"""Writes THIRD-PARTY-LICENSES.md: every library and font that becomes part of the program, with the texts of their licenses.

    python tools/third-party.py           write it again, after libraries were added, removed or updated
    python tools/third-party.py --check   only tell whether the list in it is still right; fails if not

Needs Python 3 and cargo, nothing else. The texts come from the sources that cargo has downloaded.
"""
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FILE = ROOT / "THIRD-PARTY-LICENSES.md"
TARGETS = {
    "x86_64-pc-windows-msvc": "Windows",
    "aarch64-apple-darwin": "macOS",
    "x86_64-apple-darwin": "macOS",
}
# Where there is a choice, the first of these that is offered. The short ones come first.
PREFERRED = ["MIT", "Zlib", "ISC", "BSL-1.0", "BSD-2-Clause", "BSD-3-Clause", "Unicode-3.0", "0BSD", "MIT-0", "Apache-2.0"]

# What a text has to contain, without regard to spaces and line ends, to be taken for one of these licenses.
MARKS = [
    ("GPL", "GNU GENERAL PUBLIC LICENSE"),
    ("Apache-2.0", "Apache License Version 2.0, January 2004"),
    ("OFL-1.1", "SIL OPEN FONT LICENSE Version 1.1"),
    ("Ubuntu-font-1.0", "UBUNTU FONT LICENCE Version 1.0"),
    ("Unicode-3.0", "UNICODE LICENSE V3"),
    ("BSL-1.0", "Boost Software License - Version 1.0"),
    ("CC0-1.0", "CC0 1.0 Universal"),
    ("Unlicense", "This is free and unencumbered software released into the public domain"),
    ("Zlib", "This software is provided 'as-is', without any express or implied warranty"),
    ("bzip2-1.0.6", "and the following disclaimer. 2. The origin of this software must not be misrepresented"),
    ("BSD-3-Clause", "may be used to endorse or promote products derived"),
    ("BSD-2-Clause", "Redistributions in binary form must reproduce the above copyright"),
    ("ISC", "Permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby granted, provided"),
    ("MIT", "The above copyright notice and this permission notice"),
    ("MIT-0", "Permission is hereby granted, free of charge, to any person obtaining a copy"),
    ("0BSD", "Permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby granted."),
]

MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation
files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy,
modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES
OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE
LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""

# Named in the sources of these packages, but not contained in them.
CHROMIUM = """Parts are derived from Chromium's accessibility abstraction.

Copyright 2015, 2018, 2021 The Chromium Authors. All rights reserved.

Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following
conditions are met:

   * Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.
   * Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following
disclaimer in the documentation and/or other materials provided with the distribution.
   * Neither the name of Google Inc. nor the names of its contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING,
BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT
SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE."""

INTRO = """# Third-party licenses

Faster File Explorer itself is under the [MIT license](LICENSE). The program also contains the libraries and fonts below, which
belong to their authors. Written by `tools/third-party.py`; please do not edit.

## Fonts

Used only for characters that the fonts of the system do not have. All of them come with the library `epaint_default_fonts`,
under which their licenses are found below.

| Font | License |
|---|---|
| Hack | MIT, and the license of Bitstream Vera |
| Noto Emoji | OFL-1.1 |
| Ubuntu Light | Ubuntu-font-1.0 |
| emoji-icon-font | MIT |
| egui-icons (a part of emoji-icon-font) | MIT |

## Rust

The standard library of [Rust](https://www.rust-lang.org), by the Rust Project Contributors, is used under the Apache License 2.0;
the text is below. Its parts by others are listed in <https://github.com/rust-lang/rust/blob/master/COPYRIGHT>.

## Libraries

Where there is a choice of licenses, one of them is used, and only its text is repeated below. A few packages do not contain
the text of their license; for them it is the usual one, with the authors that the package names.
"""


def cargo(*args):
    done = subprocess.run(["cargo", *args], cwd=ROOT, stdout=subprocess.PIPE, encoding="utf-8")
    if done.returncode:
        sys.exit(f"cargo {args[0]} failed")
    return done.stdout


def libraries():
    """(name, version) -> (license, systems). Without what is needed only for building or testing."""
    found = {}
    for target, system in TARGETS.items():
        lines = cargo(
            "tree", "--locked", "-p", "new_file_explorer", "-e", "normal,no-proc-macro", "--target", target,
            "--prefix", "none", "--no-dedupe", "--format", "{p}|{l}",
        )
        for line in set(lines.splitlines()):
            package, license = line.split("|")
            name, version, *rest = package.split(" ")
            # Those of this project are followed by their path.
            if not rest:
                found.setdefault((name, version.removeprefix("v")), (license, set()))[1].add(system)
    return found


def table(found):
    rows = ["| Library | Version | License | In the program for |", "|---|---|---|---|"]
    for (name, version), (license, systems) in sorted(found.items()):
        link = f"[{name}](https://crates.io/crates/{name}/{version})"
        rows.append(f"| {link} | {version} | {license.replace('/', ' OR ').replace('  ', ' ')} | {', '.join(sorted(systems, reverse=True))} |")
    return "\n".join(rows) + "\n"


def chosen(license):
    """The licenses that are made use of: all that are joined by AND, and one of those joined by OR."""
    picked = set()
    for part in re.split(r"\s+AND\s+", license):
        offered = [o.strip(" ()") for o in re.split(r"\s+OR\s+|/", part)]
        best = next((p for p in PREFERRED if p in offered), None)
        picked.add(best or offered[0])
    return picked


def squeeze(text):
    return " ".join(text.split())


def kind(text):
    text = squeeze(text).lower()
    return next((name for name, mark in MARKS if mark.lower() in text), None)


def texts_in(folder):
    """(license, text) of the texts in a package, without its tests and examples. The license of notices is `None`."""
    name = re.compile(r"(un)?licen[cs]e|copying|copyright|notice|ofl|ufl", re.I)
    for path in sorted(folder.rglob("*")):
        inner = path.relative_to(folder)
        if {"tests", "examples", "benches"} & set(inner.parts) or not path.is_file():
            continue
        if path.suffix.lower() in ("", ".txt", ".md", ".mit") or name.fullmatch(path.stem):
            if name.match(path.name) and path.suffix != ".rs" or inner.parts[0] == "fonts" and path.suffix == ".txt":
                text = path.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip()
                yield None if re.search("third|notice", path.name, re.I) else kind(text), text


def collect(found):
    """Text -> the libraries it belongs to. The same text is kept once."""
    metadata = json.loads(cargo("metadata", "--locked", "--format-version", "1"))
    packages = {(p["name"], p["version"]): p for p in metadata["packages"]}
    used, apache, missing = {}, None, []

    def add(text, library):
        libraries = used.setdefault(squeeze(text), (text, []))[1]
        if library not in libraries:
            libraries.append(library)

    for (name, version), (license, _) in sorted(found.items()):
        package = packages[name, version]
        folder = Path(package["manifest_path"]).parent
        library, needed = f"{name} {version}", chosen(license)
        texts = list(texts_in(folder))
        apache = apache or next((t for k, t in texts if k == "Apache-2.0" and "APPENDIX" in t), None)
        have = {k for k, _ in texts}
        # Others that are offered instead need not be repeated; what is not known might be important.
        for known, text in texts:
            if known is None or known in needed:
                add(text, library)
        if name.startswith("accesskit") and any("LICENSE.chromium" in p.read_text(encoding="utf-8") for p in folder.rglob("*.rs")):
            add(CHROMIUM, library)
        lacking = needed - have
        # This one asks for its text only, and not for a line about the copyright that the package does not have either.
        if lacking == {"MIT"} and "Apache-2.0" in license:
            lacking = {"Apache-2.0"}
        missing += [(library, one, package) for one in sorted(lacking)]
    for library, one, package in missing:
        same = [t for t, _ in used.values() if kind(t) == one]
        if one == "Apache-2.0":
            add(apache, library)
        elif one == "MIT":
            authors = ", ".join(re.sub(r"\s*<.*?>", "", a) for a in package["authors"]) or f"the authors of {package['name']}"
            add(f"Copyright (c) {authors}\n\n{MIT}", library)
        elif one == "BSL-1.0" and same:
            add(same[0], library)
        else:
            sys.exit(f"{library}: no text for {one}")
    return used.values()


def write(found):
    parts = [INTRO, table(found), "\n## Texts\n"]
    for text, libraries in sorted(collect(found), key=lambda t: t[1]):
        # No text contains such a line itself.
        parts.append(f"\n### {', '.join(libraries)}\n\n~~~~text\n{text}\n~~~~\n")
    clean = "\n".join(line.rstrip() for line in "\n".join(parts).split("\n"))
    FILE.write_text(clean, encoding="utf-8", newline="\n")


def main():
    found = libraries()
    if "--check" not in sys.argv[1:]:
        return write(found)
    there = set(FILE.read_text(encoding="utf-8").splitlines()) if FILE.exists() else set()
    rows = table(found).splitlines()
    old = {line for line in there if line.startswith("| [")}
    wrong = sorted(old ^ {row for row in rows if row.startswith("| [")})
    if wrong:
        sys.exit("\n".join([f"{FILE.name} is out of date. Run: python tools/third-party.py", *wrong]))
    print(f"{FILE.name} is up to date: {len(old)} libraries")


if __name__ == "__main__":
    main()
