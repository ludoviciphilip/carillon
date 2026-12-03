#!/usr/bin/env bash
# Publica uma versão: compila Linux (portável, Ubuntu 22.04) + Windows, monta os
# instaladores/pacotes, assina o manifesto e sobe no GitHub.
#   bash scripts/release.sh 0.6.0 notas.md
# A chave privada fica em ~/.config/carillon/release.key (NUNCA no repositório).
# O app instalado procura releases/latest/download/latest.json, confere a
# assinatura com a chave pública embutida (carillon-core/src/release.rs) e o SHA-256.
set -euo pipefail
V=${1:?versão}; NOTES=${2:?arquivo de notas}
grep -q "^version = \"$V\"" Cargo.toml || { echo "Cargo.toml não está em $V"; exit 1; }
cargo test -q -p carillon-core -p carillon-voice -p carillon-screen -p carillon

# Linux: dentro do Ubuntu 22.04, para rodar em qualquer distro (glibc 2.35)
bash packaging/linux/build-portable.sh
LINUX_BIN=target/ubuntu22/release/carillon
# Windows
XWIN_ACCEPT_LICENSE=1 cargo xwin build --release --target x86_64-pc-windows-msvc -p carillon
WIN_EXE=target/x86_64-pc-windows-msvc/release/carillon.exe

OUT=dist/release-$V; rm -rf "$OUT"; mkdir -p "$OUT"
cp "$LINUX_BIN" "$OUT/carillon-linux-x86_64"
cp "$WIN_EXE" "$OUT/carillon-windows-x86_64.exe"

# Linux: AppImage, .deb, Arch, .tar.gz
python3 packaging/linux/build.py "$V" "$LINUX_BIN" "$OUT"

# Windows: instalador (NSIS, baixado do Debian na primeira vez) + zip portátil
NSIS=$HOME/.local/share/carillon-build/nsis
if [ ! -x "$NSIS/usr/bin/makensis" ]; then
  mkdir -p "$NSIS"
  for f in nsis_3.13-1_amd64.deb nsis-common_3.13-1_all.deb; do
    curl -sfL "https://deb.debian.org/debian/pool/main/n/nsis/$f" | bsdtar -xOf - 'data.tar.*' | bsdtar -xf - -C "$NSIS"
  done
fi
NSISDIR=$NSIS/usr/share/nsis "$NSIS/usr/bin/makensis" -V2 -DVERSION="$V" -DEXE="$PWD/$WIN_EXE" \
  -DICON="$PWD/crates/carillon/assets/carillon.ico" -DREADME="$PWD/dist/LEIA-ME-CARILLON.txt" \
  -DOUTFILE="$PWD/$OUT/Carillon-Setup.exe" packaging/windows/carillon.nsi
cp "$WIN_EXE" dist/Carillon.exe
python3 - <<PY
import zipfile
with zipfile.ZipFile('$OUT/carillon-windows.zip','w',zipfile.ZIP_DEFLATED) as z:
    z.write('dist/Carillon.exe','Carillon.exe'); z.write('dist/LEIA-ME-CARILLON.txt','LEIA-ME-CARILLON.txt')
PY

# manifesto assinado (binários + AppImage)
cargo run -q -p carillon-core --example release -- sign "$V" "$NOTES" "$OUT"

git tag -f "v$V" && git push -f origin "v$V" && git push origin HEAD:master
gh release create "v$V" --title "Carillon $V" --notes-file "$NOTES" \
  "$OUT/Carillon-Setup.exe" "$OUT/carillon-windows.zip" "$OUT/carillon-windows-x86_64.exe" \
  "$OUT/Carillon-x86_64.AppImage" "$OUT/carillon_${V}_amd64.deb" "$OUT/carillon-bin-$V-1-x86_64.pkg.tar.zst" \
  "$OUT/carillon-$V-linux-x86_64.tar.gz" "$OUT/carillon-linux-x86_64" \
  "$OUT/latest.json" "$OUT/latest.json.sig"

# faxina: guarda só os 3 últimos releases em dist/ e não deixa o target/ passar de 40 GB
# (o build de testes acumula cópias velhas a cada mudança; chegou a 300 GB)
ls -d dist/release-* 2>/dev/null | sort -V | head -n -3 | xargs -r rm -rf
if [ "$(du -s --block-size=1G target 2>/dev/null | cut -f1)" -gt 40 ]; then
  echo "target/ passou de 40 GB: limpando o build de desenvolvimento"
  cargo clean --profile dev -q
fi
