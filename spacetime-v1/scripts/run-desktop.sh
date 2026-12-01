#!/usr/bin/env bash
# Build and launch the Spacetime native workspace shell.
#
#   ./scripts/run-desktop.sh            # debug build (fast to iterate)
#   ./scripts/run-desktop.sh --release  # optimized build
#   ./scripts/run-desktop.sh --cli ...  # run a spacetime-ctl subcommand instead of the window
#
# The window is the Block 12 mixed-workspace shell. It opens without a guest; the terminal tab only
# needs a kernel/busybox once you try to start one, and the AI surface tiles are RAM-only snapshots
# driven by the ledger, so nothing here needs a network, an account, a model, or a wallet.
#
# Everything is offline by construction. There is no daemon, no background service, and no port to
# open: the process you see is the whole app.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
profile="dev"
mode="desktop"
passthrough=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    --release) profile="release" ;;
    --debug) profile="dev" ;;
    --cli) mode="cli" ;;
    -h | --help)
      # Print the header comment block only: from line 2 up to the last `# ` line.
      awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    --)
      shift
      passthrough+=("$@")
      break
      ;;
    *) passthrough+=("$1") ;;
  esac
  shift
done

case "$profile" in
  dev) out="debug" ;;
  release) out="release" ;;
  *) echo "internal: bad profile $profile" >&2; exit 2 ;;
esac

# Fail on a missing toolchain here, where it can be explained, rather than at the cargo invocation
# with `cargo: command not found` and a 127.
if ! command -v cargo >/dev/null 2>&1; then
  cat >&2 <<'EOF'
run-desktop: no Rust toolchain found (`cargo` is not on PATH).

Install Rust from https://rustup.rs — the repository pins `rust-version = "1.88"`:

    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
    . "$HOME/.cargo/env"

The window also needs X11 and OpenGL. On Debian/Ubuntu:

    sudo apt-get install -y build-essential pkg-config libxkbcommon-x11-0 libgl1 libgl1-mesa-dri
EOF
  exit 2
fi

# The window is built against eframe's `x11` feature only -- there is no Wayland backend in this
# build. A compositor that exports WAYLAND_DISPLAY but not DISPLAY (no XWayland) would otherwise
# pass this guard and then fail deep inside glutin, so the check is about X11, not "a display".
if [[ "$mode" == "desktop" && -z "${DISPLAY:-}" ]]; then
  if [[ -n "${WAYLAND_DISPLAY:-}" ]]; then
    cat >&2 <<'EOF'
run-desktop: this build needs X11, and DISPLAY is unset (only WAYLAND_DISPLAY is set).

The window is compiled with eframe's `x11` feature, so it has no native Wayland backend. Either
enable XWayland on your compositor, or run it without a window:

    ./scripts/run-desktop.sh --cli workspace
EOF
    exit 2
  fi
  cat >&2 <<'EOF'
run-desktop: no graphical display detected (DISPLAY is unset).

This launches a native window. Run it from a desktop session, or over SSH with X forwarding:

    ssh -X you@host  ./scripts/run-desktop.sh

On a headless machine you can still drive the app without a window:

    ./scripts/run-desktop.sh --cli workspace
    ./scripts/run-desktop.sh --cli verify --out target/verify.toml
EOF
  exit 2
fi

if [[ "$mode" == "cli" ]]; then
  # --cli honours --release too, so the flag never means different things in different modes.
  cargo build --locked --manifest-path "$root/Cargo.toml" --target-dir "$root/target" \
    -p spacetime-ctl --profile "$profile"
  exec "$root/target/$out/spacetime-ctl" "${passthrough[@]+"${passthrough[@]}"}"
fi

# One cargo invocation builds both binaries so `--worker` (the in-process CLI shim) is present.
# `-p` already selects the packages' only binaries, so `--bin` is redundant here.
#
# The workspace release profile uses LTO, a single codegen unit, and `panic = "abort"`, so a first
# --release build is much slower than the debug one. That is a real cost, not a hang.
cargo build --locked --manifest-path "$root/Cargo.toml" --target-dir "$root/target" \
  -p spacetime-gui -p spacetime-ctl --profile "$profile"

# Do not cd: relative paths the user passes belong to their shell, not to the repository.
exec "$root/target/$out/spacetime-gui" "${passthrough[@]+"${passthrough[@]}"}"
