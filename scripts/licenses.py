"""Write the licence notices of every Rust library in the macOS build to one text file."""
import json
import pathlib
import subprocess
import sys

root = pathlib.Path(__file__).resolve().parent.parent
meta = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--format-version", "1", "--filter-platform", "aarch64-apple-darwin"],
    cwd=root))
used = {node["id"] for node in meta["resolve"]["nodes"]}
packages = sorted((p for p in meta["packages"] if p["id"] in used and p["name"] != "dmem"),
                  key=lambda p: (p["name"], p["version"]))

out = ["Third-party libraries used by dmem", "=" * 35, ""]
missing = []
for p in packages:
    folder = pathlib.Path(p["manifest_path"]).parent
    files = sorted(f for f in folder.iterdir() if f.is_file()
                   and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE")))
    out += ["-" * 72, f"{p['name']} {p['version']}", f"Licence: {p.get('license') or 'see text below'}"]
    if p.get("repository"):
        out.append(f"Source: {p['repository']}")
    if p.get("authors"):
        out.append("Authors: " + ", ".join(a.split("<")[0].strip() for a in p["authors"]))
    if p["name"] == "softbuffer":
        out.append("Modified for dmem: the macOS backend uses premultiplied alpha, for a transparent window.")
    out.append("")
    if not files:
        missing.append(p["name"])
        out += ["(This package ships no licence file. Standard texts are at the end.)", ""]
    for f in files:
        out += [f"[{f.name}]", f.read_text(errors="replace").strip(), ""]

# Standard texts for packages that ship none.
vendored = root / "vendor" / "softbuffer"
mit = (vendored / "LICENSE-MIT").read_text()
mit = "MIT License\n\nCopyright (c) the respective authors\n\n" + mit[mit.index("Permission is hereby granted"):]
out += ["=" * 72, "Standard licence texts", "", mit.strip(), "",
        (vendored / "LICENSE-APACHE").read_text().strip(), ""]

pathlib.Path(sys.argv[1]).write_text("\n".join(out))
print(f"licences: {len(packages)} packages, {len(missing)} without their own file: {', '.join(missing) or 'none'}")
