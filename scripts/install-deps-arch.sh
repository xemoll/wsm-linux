#!/usr/bin/env bash
# Install Hayate build and runtime dependencies on Arch Linux / Omarchy.
set -euo pipefail
if ! command -v pacman >/dev/null 2>&1; then
  echo "error: pacman not found — this script is for Arch Linux / Omarchy" >&2
  exit 1
fi
pkgs=(
  base-devel cmake ninja rust
  qemu-full openssh curl python
)
echo "installing: ${pkgs[*]}"
sudo pacman -S --needed --noconfirm "${pkgs[@]}"
echo
command -v dmg2img >/dev/null || echo "Install dmg2img separately for recovery conversion."
echo "Next, from the project directory: make && sudo make install"
