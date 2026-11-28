#!/usr/bin/env python3
"""Pacotes do Carillon para Linux, a partir do binário já compilado.

    python3 packaging/linux/build.py <versão> <binário> <pasta-de-saída>

Gera:
  Carillon-x86_64.AppImage           roda em qualquer distro; se atualiza sozinho
  carillon_<v>_amd64.deb             Debian, Ubuntu, Mint, Pop!_OS...
  carillon-bin-<v>-1-x86_64.pkg.tar.zst   Arch, CachyOS, Manjaro, EndeavourOS
  carillon-<v>-linux-x86_64.tar.gz   binário + ícone + .desktop

Os pacotes .deb/.pkg instalam em /usr (do sistema): esses não se trocam sozinhos,
o app avisa da versão nova e o gerenciador de pacotes atualiza.
"""

import io
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
ASSETS = ROOT / "crates/carillon/assets"
TOOLS = Path.home() / ".local/share/carillon-build"
APPIMAGETOOL_URL = "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage"
DESCRIPTION = "Conversas, voz, tela e arquivos direto de PC para PC, sem servidor central"


def layout(root: Path, binary: Path, bindir="usr/bin"):
    """Árvore /usr comum a todos os formatos."""
    (root / bindir).mkdir(parents=True, exist_ok=True)
    shutil.copy2(binary, root / bindir / "carillon")
    os.chmod(root / bindir / "carillon", 0o755)
    apps = root / "usr/share/applications"
    apps.mkdir(parents=True, exist_ok=True)
    shutil.copy2(HERE / "carillon.desktop", apps / "carillon.desktop")
    for size, src in [(256, "icon-256.png"), (512, "icon-512.png")]:
        d = root / f"usr/share/icons/hicolor/{size}x{size}/apps"
        d.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ASSETS / src, d / "carillon.png")


def appimage(version: str, binary: Path, out: Path):
    TOOLS.mkdir(parents=True, exist_ok=True)
    tool = TOOLS / "appimagetool-x86_64.AppImage"
    if not tool.exists():
        print("baixando appimagetool…")
        urllib.request.urlretrieve(APPIMAGETOOL_URL, tool)
        tool.chmod(0o755)
    app = out / "AppDir"
    shutil.rmtree(app, ignore_errors=True)
    layout(app, binary)
    shutil.copy2(HERE / "carillon.desktop", app / "carillon.desktop")
    shutil.copy2(ASSETS / "icon-256.png", app / "carillon.png")
    shutil.copy2(ASSETS / "icon-256.png", app / ".DirIcon")
    run = app / "AppRun"
    run.write_text('#!/bin/sh\nHERE="$(dirname "$(readlink -f "$0")")"\nexec "$HERE/usr/bin/carillon" "$@"\n')
    run.chmod(0o755)
    target = out / "Carillon-x86_64.AppImage"
    env = dict(os.environ, ARCH="x86_64", APPIMAGE_EXTRACT_AND_RUN="1", VERSION=version)
    subprocess.run([str(tool), "--no-appstream", str(app), str(target)], check=True, env=env,
                   stdout=subprocess.DEVNULL)
    shutil.rmtree(app)
    return target


def _tar_bytes(root: Path) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz", format=tarfile.GNU_FORMAT) as t:
        for p in sorted(root.rglob("*")):
            rel = "./" + str(p.relative_to(root))
            info = t.gettarinfo(str(p), rel)
            info.uid = info.gid = 0
            info.uname = info.gname = "root"
            info.mtime = int(time.time())
            if p.is_file():
                with open(p, "rb") as f:
                    t.addfile(info, f)
            else:
                t.addfile(info)
    return buf.getvalue()


def _ar(members) -> bytes:
    out = io.BytesIO()
    out.write(b"!<arch>\n")
    for name, data in members:
        hdr = f"{name:<16}{int(time.time()):<12}0     0     100644  {len(data):<10}`\n".encode()
        out.write(hdr)
        out.write(data)
        if len(data) % 2:
            out.write(b"\n")
    return out.getvalue()


def deb(version: str, binary: Path, out: Path):
    root = out / "deb-root"
    shutil.rmtree(root, ignore_errors=True)
    layout(root, binary)
    size_kb = sum(p.stat().st_size for p in root.rglob("*") if p.is_file()) // 1024
    control = (
        "Package: carillon\n"
        f"Version: {version}\n"
        "Section: net\n"
        "Priority: optional\n"
        "Architecture: amd64\n"
        "Maintainer: Luis Felipe <ludoviciphilip@users.noreply.github.com>\n"
        "Depends: libc6 (>= 2.35), libgcc-s1, libstdc++6, libasound2t64 | libasound2, "
        "libpipewire-0.3-0t64 | libpipewire-0.3-0\n"
        f"Installed-Size: {size_kb}\n"
        "Homepage: https://github.com/ludoviciphilip/carillon\n"
        f"Description: {DESCRIPTION}\n"
        " Amigos, mensagens, guildas, chamadas de voz e compartilhamento de tela\n"
        " ponto a ponto (iroh/QUIC), sem servidor central.\n"
    )
    ctl = out / "deb-control"
    shutil.rmtree(ctl, ignore_errors=True)
    ctl.mkdir()
    (ctl / "control").write_text(control)
    target = out / f"carillon_{version}_amd64.deb"
    target.write_bytes(_ar([
        ("debian-binary", b"2.0\n"),
        ("control.tar.gz", _tar_bytes(ctl)),
        ("data.tar.gz", _tar_bytes(root)),
    ]))
    shutil.rmtree(root)
    shutil.rmtree(ctl)
    return target


def arch(version: str, binary: Path, out: Path):
    if not shutil.which("makepkg"):
        print("sem makepkg: pulando o pacote do Arch")
        return None
    work = out / "arch"
    shutil.rmtree(work, ignore_errors=True)
    work.mkdir()
    shutil.copy2(binary, work / "carillon")
    shutil.copy2(HERE / "carillon.desktop", work / "carillon.desktop")
    shutil.copy2(ASSETS / "icon-256.png", work / "icon-256.png")
    shutil.copy2(ASSETS / "icon-512.png", work / "icon-512.png")
    (work / "PKGBUILD").write_text(f"""pkgname=carillon-bin
pkgver={version}
pkgrel=1
pkgdesc="{DESCRIPTION}"
arch=('x86_64')
url="https://github.com/ludoviciphilip/carillon"
license=('MIT')
depends=('glibc' 'gcc-libs' 'alsa-lib' 'pipewire')
provides=('carillon')
conflicts=('carillon')
options=('!strip' '!debug')
source=('carillon' 'carillon.desktop' 'icon-256.png' 'icon-512.png')
sha256sums=('SKIP' 'SKIP' 'SKIP' 'SKIP')

package() {{
  install -Dm755 carillon "$pkgdir/usr/bin/carillon"
  install -Dm644 carillon.desktop "$pkgdir/usr/share/applications/carillon.desktop"
  install -Dm644 icon-256.png "$pkgdir/usr/share/icons/hicolor/256x256/apps/carillon.png"
  install -Dm644 icon-512.png "$pkgdir/usr/share/icons/hicolor/512x512/apps/carillon.png"
}}
""")
    env = dict(os.environ, PKGDEST=str(out), PKGEXT=".pkg.tar.zst")
    subprocess.run(["makepkg", "-f", "--nodeps", "--noconfirm"], cwd=work, check=True, env=env,
                   stdout=subprocess.DEVNULL)
    shutil.rmtree(work)
    return out / f"carillon-bin-{version}-1-x86_64.pkg.tar.zst"


def targz(version: str, binary: Path, out: Path):
    root = out / f"carillon-{version}"
    shutil.rmtree(root, ignore_errors=True)
    root.mkdir()
    shutil.copy2(binary, root / "carillon")
    shutil.copy2(HERE / "carillon.desktop", root / "carillon.desktop")
    shutil.copy2(ASSETS / "icon-256.png", root / "carillon.png")
    target = out / f"carillon-{version}-linux-x86_64.tar.gz"
    with tarfile.open(target, "w:gz") as t:
        t.add(root, arcname=f"carillon-{version}")
    shutil.rmtree(root)
    return target


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    version, binary, out = sys.argv[1], Path(sys.argv[2]).resolve(), Path(sys.argv[3]).resolve()
    out.mkdir(parents=True, exist_ok=True)
    for f in (appimage, deb, arch, targz):
        p = f(version, binary, out)
        if p:
            print(f"{p.name}  ({p.stat().st_size / 1e6:.1f} MB)")


if __name__ == "__main__":
    main()
