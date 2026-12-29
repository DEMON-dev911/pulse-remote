#!/bin/sh
# Installs the latest Pulse Remote release (pulse-agent and pulse-hub) on macOS or Linux.
#   curl -fsSL https://raw.githubusercontent.com/DEMON-dev911/pulse-remote/main/install.sh | sh
set -eu

die() { echo "error: $*" >&2; exit 1; }

# Everything runs from main, so a half-downloaded script does nothing.
main() {
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) target=aarch64-apple-darwin ;;
    Darwin-x86_64) target=x86_64-apple-darwin ;;
    Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
    Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-gnu ;;
    *) die "no release for $(uname -s) $(uname -m); build from source (see the README)" ;;
  esac
  base="${PULSE_BASE_URL:-https://github.com/DEMON-dev911/pulse-remote/releases/latest/download}"
  bin="${PULSE_INSTALL_DIR:-$HOME/.local/bin}"
  file="pulse-remote-$target.tar.gz"

  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  echo "Downloading $file..."
  curl -fsSL "$base/$file" -o "$tmp/$file" || die "download failed: $base/$file"
  curl -fsSL "$base/$file.sha256" -o "$tmp/$file.sha256" || die "checksum download failed"
  if command -v sha256sum >/dev/null 2>&1; then check="sha256sum -c"; else check="shasum -a 256 -c"; fi
  (cd "$tmp" && $check "$file.sha256" >/dev/null) || die "checksum mismatch, nothing installed"

  tar -xzf "$tmp/$file" -C "$tmp"
  mkdir -p "$bin"
  for name in pulse-agent pulse-hub; do
    # Replace rather than overwrite, so a running agent is not corrupted.
    rm -f "$bin/$name"
    cp "$tmp/$name" "$bin/$name"
    chmod 755 "$bin/$name"
  done
  echo "Installed pulse-agent and pulse-hub to $bin"

  if [ "$(uname -s)" = Linux ] && ldd "$bin/pulse-agent" 2>/dev/null | grep -q "not found"; then
    echo "Some system libraries are missing. On Debian/Ubuntu:"
    echo "  sudo apt-get install -y libxcb1 libxrandr2 libdbus-1-3 libpipewire-0.3-0 libwayland-client0 libegl1 libgbm1"
  fi

  case ":$PATH:" in
    *":$bin:"*) ;;
    *)
      case "${SHELL:-}" in
        */zsh) rc="$HOME/.zshrc" ;;
        */bash) rc="$HOME/.bashrc" ;;
        *) rc="$HOME/.profile" ;;
      esac
      printf '\nexport PATH="%s:$PATH"\n' "$bin" >>"$rc"
      echo "Added $bin to PATH in $rc. Open a new terminal."
      ;;
  esac

  echo
  echo "Main laptop:        pulse-hub start"
  echo "Laptop to control:  pulse-agent pair --hub ws://<HOST_IP>:8080 --token <CODE>"
}

main
