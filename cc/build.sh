#!/bin/sh
# Builds the C compiler the hunters get as /usr/lib/cc/wcc.wasm: xcc's wcc
# (https://github.com/tyfkda/xcc), which preprocesses, compiles and links C to a
# wasm32 WASI module in one process. wcc itself is built with wasi-sdk and
# libpocket like any other guest; the programs it builds link xcc's own libc
# (lib/wlibc.a) and are made loadable by the host's wasm.finalize tool.
#
# Outputs, all committed so building this crate needs no C toolchain:
#   wcc.wasm          the compiler, asyncified
#   sysroot/include   xcc's libc headers  -> /usr/include
#   sysroot/lib       wcrt0.a, wlibc.a    -> /usr/lib
#
# Needs a checkout of pocket (https://github.com/undrgrnd-labs/pocket) at the
# commit Cargo.toml pins, for its wasi-sdk, libpocket and asyncify script: set
# POCKET to it, or keep it next to this repository.
set -eu

crate=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$crate/.." && pwd)
pocket=${POCKET:-$root/../pocket}
sdk=$("$pocket/scripts/wasi-sdk.sh")
rev=659a1773f20499864a8c3fdc7cd25cb506092bc1
xcc=$root/target/cc/xcc
build=$root/target/cc/obj

if [ ! -d "$xcc/.git" ]; then
  mkdir -p "$(dirname "$xcc")"
  git clone -q https://github.com/tyfkda/xcc.git "$xcc"
fi
git -C "$xcc" fetch -q origin "$rev" 2>/dev/null || true
git -C "$xcc" checkout -q "$rev"

# xcc's libc for wasm, built by a native wcc (which needs only the host cc).
(cd "$xcc" && export PATH="$sdk/bin:$PATH" && make -s -j8 wcc && make -s wcc-libs)

rm -rf "$build"
mkdir -p "$build"
cc="$sdk/bin/clang --target=wasm32-wasip1 --sysroot=$sdk/share/wasi-sysroot"
cflags="-O2 -g0 -std=c11 -D_DEFAULT_SOURCE -D_GNU_SOURCE -D_WASI_EMULATED_SIGNAL
  -DXCC_TARGET_ARCH=XCC_ARCH_WASM -Wno-everything
  -I$xcc/src/util -I$xcc/src/cpp -I$xcc/src/cc/frontend -I$xcc/src/cc -I$xcc/src/_debug
  -I$crate/shim"
sources="$xcc/src/wcc/*.c $xcc/src/cc/frontend/*.c $xcc/src/util/archive.c
  $xcc/src/cpp/preprocessor.c $xcc/src/cpp/pp_parser.c $xcc/src/cpp/macro.c
  $xcc/src/util/util.c $xcc/src/util/table.c $crate/shim/*.c"
for source in $sources; do
  $cc $cflags -c "$source" -o "$build/$(basename "$source" .c).o"
done

# libpocket goes in whole: libc reaches its overrides only through weak symbols.
$cc -Wl,--strip-all -Wl,--export=__stack_pointer -Wl,-z,stack-size=1048576 \
  -o "$build/wcc.wasm" "$build"/*.o \
  -Wl,--whole-archive "$pocket/crates/pocket-wasi/libpocket/libpocket.a" -Wl,--no-whole-archive \
  -lwasi-emulated-signal
"$pocket/scripts/asyncify.sh" "$build/wcc.wasm" "$crate/wcc.wasm"

rm -rf "$crate/sysroot"
mkdir -p "$crate/sysroot/lib"
cp -R "$xcc/include" "$crate/sysroot/include"
rm -rf "$crate/sysroot/include/mach" "$crate/sysroot/include/mach-o"
cp "$xcc/lib/wcrt0.a" "$xcc/lib/wlibc.a" "$crate/sysroot/lib/"
ls -l "$crate/wcc.wasm"
