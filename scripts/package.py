"""Build local release assets from Rust binaries. Requires Python 3.11+ and Pillow."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[1]
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]
DIST = ROOT / "dist"
NAME = f"PhotoManager-{VERSION}"
BIN = "photo-manager"


def notices():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version=1"], cwd=ROOT
    ))
    parts = ["Photo Manager third-party dependency notices (including build and target dependencies)"]
    for pkg in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
        if not pkg["source"]:
            continue
        parts.append(f"\n{'=' * 64}\n{pkg['name']} {pkg['version']}   {pkg['license'] or ''}")
        parts.append(pkg["repository"] or f"https://crates.io/crates/{pkg['name']}")
        for file in sorted(Path(pkg["manifest_path"]).parent.iterdir()):
            if file.is_file() and file.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE")):
                parts.append(file.read_text(encoding="utf-8", errors="replace"))
    return "\n".join(parts).encode()


def icon(fmt):
    # Match the camera mark on the desktop library chooser.
    im = Image.new("RGBA", (1024, 1024))
    draw = ImageDraw.Draw(im)
    draw.rounded_rectangle((48, 48, 975, 975), 218, fill="#f3be72")
    draw.rounded_rectangle((219, 245, 805, 779), 112, outline="#272119", width=56)
    draw.ellipse((365, 365, 659, 659), outline="#272119", width=54)
    draw.ellipse((662, 333, 718, 389), fill="#272119")
    result = io.BytesIO()
    im.save(result, format=fmt)
    return result.getvalue()


def windows(binary, docs):
    if binary.read_bytes()[:2] != b"MZ":
        raise ValueError("expected Windows executable")
    target = DIST / f"{NAME}-windows-x64-setup.exe"
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp)
        for filename, data in docs.items():
            (stage / filename).write_bytes(data)
        (stage / "PhotoManager.ico").write_bytes(icon("ICO"))
        shutil.copyfile(binary, stage / f"{BIN}.exe")
        subprocess.run([os.getenv("MAKENSIS", "makensis"), "/V2", f"/DVERSION={VERSION}",
                        f"/DSTAGE={stage}", f"/DDEST={target}", ROOT / "packaging/windows.nsi"], check=True)
        with zipfile.ZipFile(DIST / f"{NAME}-windows-x64-portable.zip", "w", compression=zipfile.ZIP_DEFLATED) as z:
            for file in stage.iterdir():
                z.write(file, file.name)


def tar(files):
    data = io.BytesIO()
    with tarfile.open(mode="w:gz", fileobj=data, format=tarfile.GNU_FORMAT) as archive:
        for name, content in files.items():
            info = tarfile.TarInfo(name)
            info.mode = 0o755 if name.split("/")[-1] == BIN else 0o644
            info.size = len(content)
            archive.addfile(info, io.BytesIO(content))
    return data.getvalue()


def linux(binary, docs):
    exe = binary.read_bytes()
    if exe[:5] != b"\x7fELF\x02" or exe[18:20] != b"\x3e\0":
        raise ValueError("expected x86-64 Linux executable")
    (DIST / f"{NAME}-linux-x64.tar.gz").write_bytes(tar({
        f"{NAME}/{k}": v for k, v in {BIN: exe, **docs}.items()
    }))
    desktop = b"""[Desktop Entry]
Type=Application
Name=Photo Manager
Exec=/usr/bin/photo-manager
Icon=photo-manager
Terminal=false
Categories=Graphics;Photography;
"""
    required = max(tuple(map(int, v.split(b"."))) for v in re.findall(rb"GLIBC_([0-9]+(?:\.[0-9]+)+)", exe))
    glibc = ".".join(map(str, required))
    control = f"""Package: photo-manager
Version: {VERSION}
Architecture: amd64
Section: graphics
Priority: optional
Maintainer: Photo Manager contributors <noreply@users.noreply.github.com>
Depends: libc6 (>= {glibc}), libgcc-s1
Recommends: xdg-utils
Description: Local photo library, review and ranking in a browser
"""
    payload = {"usr/bin/photo-manager": exe,
               "usr/share/applications/photo-manager.desktop": desktop,
               "usr/share/pixmaps/photo-manager.png": icon("PNG")}
    payload.update({f"usr/share/doc/photo-manager/{k}": v for k, v in docs.items()})
    members = {"debian-binary": b"2.0\n", "control.tar.gz": tar({"control": control.encode()}),
               "data.tar.gz": tar(payload)}
    with (DIST / f"photo-manager_{VERSION}_amd64.deb").open("wb") as out:
        out.write(b"!<arch>\n")
        for name, data in members.items():
            out.write(f"{name:<16}{0:<12}{0:<6}{0:<6}{'100644':<8}{len(data):<10}`\n".encode())
            out.write(data)
            if len(data) % 2:
                out.write(b"\n")


def universal(arm, intel):
    # Fat Mach-O header, each unchanged thin image aligned to 16 KiB.
    fat = bytearray(16384)
    struct.pack_into(">II", fat, 0, 0xCAFEBABE, 2)
    for i, (path, arch) in enumerate([(intel, 0x01000007), (arm, 0x0100000C)]):
        image = path.read_bytes()
        magic, cpu, subtype = struct.unpack_from("<III", image)
        if magic != 0xFEEDFACF or cpu != arch:
            raise ValueError(f"wrong macOS slice: {path}")
        fat.extend(bytes(-len(fat) % 16384))
        struct.pack_into(">IIIII", fat, 8 + i * 20, cpu, subtype, len(fat), len(image), 14)
        fat.extend(image)
    return fat


def macos(arm, intel, docs):
    with tempfile.TemporaryDirectory() as tmp:
        app = Path(tmp) / "Photo Manager.app"
        contents = app / "Contents"
        (contents / "MacOS").mkdir(parents=True)
        resources = contents / "Resources"
        resources.mkdir()
        (resources / "PhotoManager.icns").write_bytes(icon("ICNS"))
        (contents / "Info.plist").write_bytes(plistlib.dumps({
            "CFBundleIdentifier": "io.github.yunhe12x.photo-manager",
            "CFBundleName": "Photo Manager", "CFBundlePackageType": "APPL",
            "CFBundleExecutable": BIN, "CFBundleIconFile": "PhotoManager.icns",
            "CFBundleVersion": VERSION, "CFBundleShortVersionString": VERSION,
            "LSMinimumSystemVersion": "11.0", "LSUIElement": True,
            "NSNetworkVolumesUsageDescription": "Read photos from your selected network folder.",
            "NSRemovableVolumesUsageDescription": "Read photos from your selected drive."
        }))
        exe = contents / "MacOS" / BIN
        exe.write_bytes(universal(arm, intel))
        exe.chmod(0o755)
        for name, data in docs.items():
            (resources / name).write_bytes(data)
        if sys.platform == "darwin":
            subprocess.run(["codesign", "--force", "--sign", "-", app], check=True)
            subprocess.run(["codesign", "--verify", "--strict", app], check=True)
        with zipfile.ZipFile(DIST / f"{NAME}-macOS-universal.zip", "w") as z:
            for file in sorted(app.rglob("*")):
                if file.is_file():
                    info = zipfile.ZipInfo(file.relative_to(tmp).as_posix())
                    info.create_system = 3
                    info.external_attr = (0o100755 if file == exe else 0o100644) << 16
                    z.writestr(info, file.read_bytes(), zipfile.ZIP_DEFLATED)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform", choices=["windows", "macos", "linux", "checksums"])
    parser.add_argument("binaries", nargs="*", type=Path, help="macOS takes ARM64 then x64")
    args = parser.parse_args()
    DIST.mkdir(exist_ok=True)
    if args.platform == "checksums":
        lines = [f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n"
                 for p in sorted(DIST.iterdir()) if p.is_file() and VERSION in p.name]
        if not lines:
            raise SystemExit("No versioned releases in dist/")
        (DIST / "SHA256SUMS.txt").write_text("".join(lines), encoding="utf-8", newline="\n")
        return
    docs = {"README.md": (ROOT / "README.md").read_bytes(), "THIRD-PARTY.txt": notices()}
    {"windows": windows, "linux": linux, "macos": macos}[args.platform](*args.binaries, docs)


if __name__ == "__main__":
    main()
