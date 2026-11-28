#!/usr/bin/env bash
# Publica uma versão: compila Linux + Windows, assina o manifesto e sobe no GitHub.
#   bash scripts/release.sh 0.2.1 notas.txt
# A chave privada fica em ~/.config/carillon/release.key (NUNCA no repositório).
# O app instalado procura releases/latest/download/latest.json, confere a
# assinatura com a chave pública embutida (carillon-core/src/release.rs) e o SHA-256.
set -euo pipefail
V=${1:?versão}; NOTES=${2:?arquivo de notas}
grep -q "^version = \"$V\"" Cargo.toml || { echo "Cargo.toml não está em $V"; exit 1; }
cargo test -q -p carillon-core
cargo build --release -p carillon
XWIN_ACCEPT_LICENSE=1 cargo xwin build --release --target x86_64-pc-windows-msvc -p carillon
OUT=dist/release-$V; rm -rf "$OUT"; mkdir -p "$OUT"
cp target/release/carillon "$OUT/carillon-linux-x86_64"
cp target/x86_64-pc-windows-msvc/release/carillon.exe "$OUT/carillon-windows-x86_64.exe"
cargo run -q -p carillon-core --example release -- sign "$V" "$NOTES" "$OUT"
cp "$OUT/carillon-windows-x86_64.exe" dist/Carillon.exe
cp "$OUT/carillon-linux-x86_64" dist/carillon-linux
python3 - <<PY
import zipfile
with zipfile.ZipFile('$OUT/carillon-windows.zip','w',zipfile.ZIP_DEFLATED) as z:
    z.write('dist/Carillon.exe','Carillon.exe'); z.write('dist/LEIA-ME-CARILLON.txt','LEIA-ME-CARILLON.txt')
PY
cp "$OUT/carillon-windows.zip" dist/
git tag -f "v$V" && git push -f origin "v$V"
gh release create "v$V" --title "Carillon $V" --notes-file "$NOTES" \
  "$OUT/carillon-windows.zip" "$OUT/carillon-windows-x86_64.exe" "$OUT/carillon-linux-x86_64" \
  "$OUT/latest.json" "$OUT/latest.json.sig"
