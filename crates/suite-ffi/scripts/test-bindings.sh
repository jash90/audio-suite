#!/usr/bin/env bash
# Host tests of the generated bindings: builds suite-ffi with the test
# helpers, generates Swift and Kotlin bindings from the host library, then
# compiles and runs bindings-tests/swift (swiftc) and bindings-tests/kotlin
# (kotlinc + JNA on the JVM). A missing toolchain prints SKIP.
#
#   KOTLINC   kotlinc (default: Android Studio's bundled one)
#   JNA_JAR   jna-5.x.jar (default: newest in ~/.gradle)
set -uo pipefail
cd "$(dirname "$0")/../../.."
crate=crates/suite-ffi
target="${CARGO_TARGET_DIR:-$PWD/target}"
out="$target/suite-ffi-bindings"
status=0

cargo build -q -p suite-ffi --features bindgen,test-support || exit 1
lib="$target/debug/libsuite_ffi.dylib"
rm -rf "$out" && mkdir -p "$out"
"$target/debug/uniffi-bindgen" generate --library "$lib" --language swift --out-dir "$out/swift" >/dev/null || exit 1
"$target/debug/uniffi-bindgen" generate --library "$lib" --language kotlin --out-dir "$out/kotlin" >/dev/null || exit 1

# Swift: one module map for the generated FFI header, the render header and
# the malloc probe.
if command -v swiftc >/dev/null; then
  echo "== Swift bindings"
  inc="$out/swift/include"
  mkdir -p "$inc"
  cp "$out/swift/suite_ffiFFI.h" "$crate/include/suite_ffi_render.h" "$crate/bindings-tests/swift/malloc_probe.h" "$inc/"
  cat >"$inc/module.modulemap" <<'EOF'
module suite_ffiFFI { header "suite_ffiFFI.h" export * }
module SuiteFFIRender { header "suite_ffi_render.h" export * }
module MallocProbe { header "malloc_probe.h" export * }
EOF
  clang -c -O1 "$crate/bindings-tests/swift/malloc_probe.c" -o "$out/swift/malloc_probe.o" || exit 1
  if swiftc -swift-version 6 -O -I "$inc" "$out/swift/suite_ffi.swift" "$crate/bindings-tests/swift/main.swift" \
      "$out/swift/malloc_probe.o" -L "$target/debug" -lsuite_ffi -o "$out/swift/harness" 2>"$out/swift/build.log"; then
    DYLD_LIBRARY_PATH="$target/debug" "$out/swift/harness" || status=1
  else
    echo "   swiftc failed:"; tail -20 "$out/swift/build.log"; status=1
  fi
else
  echo "== SKIP Swift bindings: no swiftc"
fi

kotlinc="${KOTLINC:-/Applications/Android Studio.app/Contents/plugins/Kotlin/kotlinc/bin/kotlinc}"
jna="${JNA_JAR:-$(find "$HOME/.gradle" -name 'jna-5*.jar' ! -name '*platform*' ! -name '*sources*' 2>/dev/null | sort -V | tail -1)}"
if [[ -x "$kotlinc" && -f "$jna" ]] && command -v java >/dev/null; then
  echo "== Kotlin bindings"
  kt_sources=$(find "$out/kotlin" -name '*.kt')
  # shellcheck disable=SC2086
  if "$kotlinc" -nowarn -cp "$jna" $kt_sources "$crate/bindings-tests/kotlin/Main.kt" -d "$out/kotlin/classes" \
      2>"$out/kotlin/build.log"; then
    stdlib="$(dirname "$kotlinc")/../lib/kotlin-stdlib.jar"
    java -Djna.library.path="$target/debug" -cp "$out/kotlin/classes:$jna:$stdlib" MainKt || status=1
  else
    echo "   kotlinc failed:"; tail -20 "$out/kotlin/build.log"; status=1
  fi
else
  echo "== SKIP Kotlin bindings: kotlinc ($kotlinc) or JNA ($jna) or java missing"
fi
exit $status
