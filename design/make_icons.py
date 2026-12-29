"""Draws the icon set. Every icon exists twice: a detailed one and a bold, simplified one for 24 px and below."""
import os, sys
out = sys.argv[1]; os.makedirs(out, exist_ok=True)
def svg(name, body, defs=""):
    open(f"{out}/{name}.svg", "w", newline="\n").write(f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><defs>{defs}</defs>{body}</svg>\n')
def grad(i, a, b): return f'<linearGradient id="{i}" x1="0" y1="0" x2="0" y2="1"><stop stop-color="{a}"/><stop offset="1" stop-color="{b}"/></linearGradient>'
def line(d, c="#fff", w=4, extra=""): return f'<path d="{d}" fill="none" stroke="{c}" stroke-width="{w}" stroke-linecap="round" stroke-linejoin="round"{extra}/>'
def fill(d, c="#fff", extra=""): return f'<path d="{d}" fill="{c}"{extra}/>'
def dot(x, y, r, c="#fff"): return f'<circle cx="{x}" cy="{y}" r="{r}" fill="{c}"/>'
def rect(x, y, w, h, r, c="#fff"): return f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" fill="{c}"/>'

# Glyphs are drawn around (32,32) in a 28 x 28 box, colour given.
G = {
 "text":   lambda c: line("M20 24h24M20 32h24M20 40h14", c),
 "doc":    lambda c: line("M20 22h24M20 30h24M20 38h24", c) + line("M20 46h12", c),
 "code":   lambda c: line("m26 23-9 9 9 9M38 23l9 9-9 9", c, 4.5),
 "image":  lambda c: dot(24, 25, 4, c) + fill("M16 44l10-12a2 2 0 0 1 3 0l5 6 4-5a2 2 0 0 1 3 0l8 11z", c),
 "video":  lambda c: fill("M25 20.500a2.5 2.5 0 0 1 3.8-2.100l17 10.900a3.2 3.2 0 0 1 0 5.400l-17 10.900a2.5 2.5 0 0 1-3.8-2.100z", c),
 "audio":  lambda c: line("M27 42V21l17-4v21", c, 4) + dot(22.5, 42, 5, c) + dot(39.5, 38, 5, c),
 "sheet":  lambda c: f'<rect x="18" y="19" width="28" height="26" rx="4" fill="none" stroke="{c}" stroke-width="4"/>' + line("M18 28h28M29 28v17", c, 4),
 "slides": lambda c: f'<path d="M32 18a14 14 0 1 0 14 14H34a2 2 0 0 1-2-2z" fill="{c}"/>' + f'<path d="M37 16.500a11.5 11.5 0 0 1 10.5 10.500H39a2 2 0 0 1-2-2z" fill="{c}"/>',
 "archive":lambda c: line("M32 16v3M32 24v3M32 32v3", c, 5) + f'<rect x="26" y="38" width="12" height="11" rx="3.5" fill="none" stroke="{c}" stroke-width="4"/>',
 "font":   lambda c: line("M20 46 32 18l12 28M24.5 37h15", c, 4.5),
 "disk":   lambda c: f'<circle cx="32" cy="32" r="14" fill="none" stroke="{c}" stroke-width="4"/>' + dot(32, 32, 4, c),
 "data":   lambda c: f'<ellipse cx="32" cy="22" rx="13" ry="5" fill="none" stroke="{c}" stroke-width="4"/>' + line("M19 22v20c0 2.8 5.8 5 13 5s13-2.2 13-5V22M19 32c0 2.8 5.8 5 13 5s13-2.2 13-5", c, 4),
 "config": lambda c: line("M20 24h24M20 40h24", c) + dot(38, 24, 5, c) + dot(26, 40, 5, c),
 "app":    lambda c: rect(18, 18, 12, 12, 3.5, c) + rect(34, 18, 12, 12, 3.5, c) + rect(18, 34, 12, 12, 3.5, c) + rect(34, 34, 12, 12, 3.5, c),
 "web":    lambda c: f'<circle cx="32" cy="32" r="14" fill="none" stroke="{c}" stroke-width="4"/>' + line("M18 32h28M32 18c5 4 7 9 7 14s-2 10-7 14c-5-4-7-9-7-14s2-10 7-14", c, 3.5),
 "mail":   lambda c: f'<rect x="17" y="21" width="30" height="22" rx="4" fill="none" stroke="{c}" stroke-width="4"/>' + line("m19 24 13 10 13-10", c, 4),
 "lock":   lambda c: rect(20, 30, 24, 17, 4, c) + line("M25 30v-5a7 7 0 0 1 14 0v5", c, 4),
 "pdf":    lambda c: line("M22 46c7-6 11-15 11-23a3 3 0 0 0-5 0c-1 6 6 16 15 17 3 0 3-4 0-4-7 0-15 3-21 7-3 2-2 4 0 3z", c, 3.5),
 "file":   lambda c: "",
}
TYPES = {  # name: glyph, light, dark
 "text": ("text", "#6fb7e6", "#3a86bd"), "document": ("doc", "#4aa8ff", "#1c6fd6"), "code": ("code", "#8b8cf8", "#5a57dc"),
 "image": ("image", "#3fd0c0", "#1197a0"), "video": ("video", "#ff8f7a", "#e5546b"), "audio": ("audio", "#c58bff", "#8c52e6"),
 "pdf": ("pdf", "#ff7d7d", "#dc3d4f"), "sheet": ("sheet", "#4bd48f", "#179c62"), "slides": ("slides", "#ffab5e", "#ec7430"),
 "archive": ("archive", "#ffcb57", "#e39a1c"), "font": ("font", "#8fa6bd", "#566f8a"), "disk": ("disk", "#7ea3c4", "#48708f"),
 "data": ("data", "#5bc5e8", "#1d86b5"), "config": ("config", "#93a9bd", "#5b748c"), "app": ("app", "#56ccff", "#1c7ed6"),
 "web": ("web", "#53c2ff", "#1f7fe0"), "mail": ("mail", "#5cc0ff", "#2a86e8"), "lock": ("lock", "#a4b4c4", "#64798e"), "file": ("file", "#a9bfd2", "#7590a8"),
}
for name, (g, a, b) in TYPES.items():
    if name == "app":
        big = rect(6, 6, 52, 52, 14, "url(#g)") + G[g]("#fff"); svg(name, big, grad("g", a, b)); svg(name + "-s", big, grad("g", a, b)); continue
    sheet = "M17 4h20.500a5 5 0 0 1 3.5 1.500L52.5 17a5 5 0 0 1 1.5 3.500V54a6 6 0 0 1-6 6H17a6 6 0 0 1-6-6V10a6 6 0 0 1 6-6z"
    fold = "M38 4.200V14a6 6 0 0 0 6 6h9.800a5 5 0 0 0-1.3-3L41 5.500a5 5 0 0 0-3-1.300z"
    glyph = f'<g transform="translate(32.5 39) scale(.8) translate(-32 -32)">{G[g]("url(#g)")}</g>' if name != "file" else ""
    # Strokes that are perfectly horizontal have an empty box, so gradients need user space.
    defs = grad("p", "#ffffff", "#dcebf6") + grad("f", "#c3dbec", "#a5c6de") + f'<linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" y1="16" x2="0" y2="48"><stop stop-color="{a}"/><stop offset="1" stop-color="{b}"/></linearGradient>'
    svg(name, fill(sheet, "url(#p)", ' stroke="#b4cee0" stroke-width="1"') + fill(fold, "url(#f)") + glyph, defs)
    svg(name + "-s", f'<path d="M16 3h21l17 17v35a6 6 0 0 1-6 6H16a6 6 0 0 1-6-6V9a6 6 0 0 1 6-6z" fill="url(#g)"/>' + fill("M37 3v11a6 6 0 0 0 6 6h11z", "#fff", ' opacity=".45"') + f'<g transform="translate(32 38) scale(.98) translate(-32 -32)">{G[g]("#fff")}</g>', grad("g", a, b))

# Folders
def folder(name, glyph="", a="#6bd0ff", b="#2590ec", back="#1673c4"):
    body = fill("M4 16a6 6 0 0 1 6-6h13.500a6 6 0 0 1 4.3 1.800L32 16h22a6 6 0 0 1 6 6v26H4z", back) + rect(4, 21, 56, 34, 6.5, "url(#g)") + fill("M10.5 21h43a6.5 6.5 0 0 1 6.5 6.500v1.200a6.5 6.5 0 0 0-6.5-6.500h-43A6.5 6.5 0 0 0 4 28.700v-1.200A6.5 6.5 0 0 1 10.5 21z", "#fff", ' opacity=".5"')
    mark = f'<g transform="translate(32 38.5) scale(.72) translate(-32 -32)" opacity=".95">{glyph}</g>' if glyph else ""
    svg(name, body + mark, grad("g", a, b)); svg(name + "-s", body + (f'<g transform="translate(32 38.5) scale(.86) translate(-32 -32)">{glyph}</g>' if glyph else ""), grad("g", a, b))
folder("folder")
down = line("M32 18v24M22 33l10 10 10-10", w=6)
folder("folder-downloads", down); folder("folder-documents", G["doc"]("#fff")); folder("folder-pictures", G["image"]("#fff"))
folder("folder-music", G["audio"]("#fff")); folder("folder-videos", G["video"]("#fff"))
folder("folder-desktop", f'<rect x="17" y="19" width="30" height="20" rx="4" fill="none" stroke="#fff" stroke-width="5"/>' + line("M26 47h12", w=5))

# Places
def place(name, body, defs=""): svg(name, body, defs); svg(name + "-s", body, defs)
B = grad("g", "#6bd0ff", "#2590ec")
place("home", fill("M29 6.800a5 5 0 0 1 6 0l20 15.700a5 5 0 0 1 2 4V51a7 7 0 0 1-7 7H14a7 7 0 0 1-7-7V26.500a5 5 0 0 1 2-4z", "url(#g)") + fill("M25 58V42a5 5 0 0 1 5-5h4a5 5 0 0 1 5 5v16z", "#fff"), B)
place("computer", rect(4, 8, 56, 38, 7, "url(#g)") + rect(9, 13, 46, 28, 3, "#0b3553") + fill("M26 46h12l2 8H24z", "#1673c4") + rect(18, 52, 28, 5, 2.5, "#6bd0ff"), B)
place("drive", '<rect x="5" y="14" width="54" height="36" rx="9" fill="url(#s)" stroke="#7fa3bd" stroke-width="1.5"/>' + fill("M5 38h54v3a9 9 0 0 1-9 9H14a9 9 0 0 1-9-9z", "#8fb1c9") + dot(49, 44, 2.8, "#23b7ff") + line("M14 44h16", "#5f86a3", 3), grad("s", "#f3f9fd", "#b4cfe2"))
place("drive-usb", rect(16, 22, 32, 38, 8, "url(#g)") + rect(22, 5, 20, 18, 3, "#cfe2ef") + rect(27, 11, 3.5, 5, 1, "#6d8ea6") + rect(33.5, 11, 3.5, 5, 1, "#6d8ea6") + dot(32, 41, 5), B)
place("network", f'<circle cx="32" cy="32" r="26" fill="url(#g)"/>' + line("M6.5 32h51M32 6c9 7 13 16 13 26s-4 19-13 26c-9-7-13-16-13-26S23 13 32 6", "#fff", 3.5), B)
place("cloud", fill("M18 52a14 14 0 0 1-2-27.900A18 18 0 0 1 50 27a12.7 12.7 0 0 1-2 25z", "url(#g)"), B)
bin_ = lambda full: (fill("M18 18l3-9 8 3 6-7 8 6 4 8z", "#a9d3ec", ' stroke="#6f94af" stroke-width="1.5" stroke-linejoin="round"') if full else "") + fill("M12 20h40l-3.3 33.500A7 7 0 0 1 41.7 60H22.300a7 7 0 0 1-7-6.5z", "url(#s)", ' stroke="#7fa3bd" stroke-width="1.5"') + rect(9, 15, 46, 7, 3.5, "#6f94af") + line("M25 30l1.2 20M39 30l-1.2 20", "#5a7f9a", 3.5)
place("recycle-empty", bin_(False), grad("s", "#eaf4fb", "#b9d2e4")); place("recycle-full", bin_(True), grad("s", "#eaf4fb", "#b9d2e4"))
place("server", rect(8, 8, 48, 21, 6, "url(#g)") + rect(8, 35, 48, 21, 6, "url(#g)") + dot(17, 18.5, 3) + dot(17, 45.5, 3) + line("M28 18.500h19M28 45.500h19", "#fff", 3.5), B)
place("link", dot(32, 32, 30, "#fff") + '<circle cx="32" cy="32" r="29" fill="none" stroke="#a9c4d8" stroke-width="2"/>' + line("M23 43c0-12 5-17 16-17M31 17l9 9-9 9", "#1c7ed6", 7))
print(len(os.listdir(out)), "icons")
