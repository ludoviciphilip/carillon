#!/usr/bin/env bash
# Compila o Carillon para Linux dentro do Ubuntu 22.04 (glibc 2.35), para o binário
# rodar em qualquer distro dos últimos anos. Saída: target/ubuntu22/release/carillon
#   bash packaging/linux/build-portable.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
IMG=carillon-build:ubuntu22
if ! podman image exists "$IMG"; then
  podman build -t "$IMG" -f packaging/linux/Containerfile packaging/linux
fi
CACHE=${CARILLON_BUILD_CACHE:-$HOME/.local/share/carillon-build/cargo-ubuntu22}
mkdir -p "$CACHE/registry" "$CACHE/git"
# fora do limite de memória do terminal (compilação com LTO come vários GB)
systemd-run --user --quiet --wait --collect --pipe -p MemoryMax=10G --working-directory="$PWD" \
  podman run --rm --userns=keep-id -v "$PWD":/src:Z \
    -v "$CACHE/registry":/opt/cargo/registry:Z -v "$CACHE/git":/opt/cargo/git:Z \
    -e CARGO_TARGET_DIR=/src/target/ubuntu22 "$IMG" \
    cargo build --release -p carillon --locked
f=target/ubuntu22/release/carillon
echo "$f: $(du -h "$f" | cut -f1), glibc máxima: $(objdump -T "$f" | grep -oE 'GLIBC_2\.[0-9]+' | sort -Vu | tail -1)"
