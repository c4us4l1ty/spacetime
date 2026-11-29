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

# A missing X11/Wayland display is the most common first-run failure and the least self-explanatory
# one: eframe aborts with a GL/winit error that says nothing about the real cause.
if [[ "$mode" == "desktop" && -z "${DISPLAY:-}" && -z "${WAYLAND_DISPLAY:-}" ]]; then
  cat >&2 <<'EOF'
run-desktop: no graphical display detected (DISPLAY and WAYLAND_DISPLAY are both unset).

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
