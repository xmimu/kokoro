#!/usr/bin/env bash
# Builds the Godot GDExtension and copies the dynamic library into bin/.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

cargo build --release -p kokoro-godot

case "$(uname -s)" in
  Darwin)
    cp target/release/libkokoro_godot.dylib examples/godot-demo/bin/libkokoro_godot.dylib
    ;;
  Linux)
    cp target/release/libkokoro_godot.so examples/godot-demo/bin/libkokoro_godot.so
    ;;
  MINGW*|MSYS*|CYGWIN*)
    cp target/release/kokoro_godot.dll examples/godot-demo/bin/kokoro_godot.dll
    ;;
  *)
    echo "Unsupported platform: $(uname -s)" >&2
    exit 1
    ;;
esac

echo "Godot library copied to examples/godot-demo/bin/. Open examples/godot-demo/project.godot in Godot 4.5+."
