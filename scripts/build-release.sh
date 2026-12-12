#!/usr/bin/env bash
# Build the single-file Linux executable published for Quark.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

TARGET="${TARGET:-x86_64-unknown-linux-musl}"
OUTPUT="dist/gogdl-quarked-linux-x86_64"

if [[ "$TARGET" == *musl* ]]; then
    MUSL_CC="${MUSL_CC:-}"
    if [[ -z "$MUSL_CC" ]]; then
        for candidate in x86_64-linux-musl-gcc musl-gcc; do
            if command -v "$candidate" >/dev/null 2>&1; then
                MUSL_CC="$candidate"
                break
            fi
        done
    fi
    if [[ -z "$MUSL_CC" ]] || ! command -v "$MUSL_CC" >/dev/null 2>&1; then
        echo "error: no musl compiler found." >&2
        echo "Install musl-tools or run: TARGET=x86_64-unknown-linux-gnu $0" >&2
        exit 1
    fi
    export CC_x86_64_unknown_linux_musl="$MUSL_CC"
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$MUSL_CC"

    MUSL_AR="${MUSL_AR:-}"
    if [[ -z "$MUSL_AR" && "$MUSL_CC" == *-gcc ]]; then
        candidate="${MUSL_CC%-gcc}-ar"
        if command -v "$candidate" >/dev/null 2>&1; then
            MUSL_AR="$candidate"
        elif command -v ar >/dev/null 2>&1; then
            MUSL_AR="ar"
        fi
    fi
    if [[ -n "$MUSL_AR" ]]; then
        export AR_x86_64_unknown_linux_musl="$MUSL_AR"
    fi
fi

cargo build --release --locked --target "$TARGET"

mkdir -p dist
cp "target/$TARGET/release/gogdl" "$OUTPUT"
strip "$OUTPUT" 2>/dev/null || true
chmod 755 "$OUTPUT"
(
    cd dist
    sha256sum "$(basename "$OUTPUT")" > "$(basename "$OUTPUT").sha256"
)

echo "Built $OUTPUT"
cat "$OUTPUT.sha256"
"$OUTPUT" --version
