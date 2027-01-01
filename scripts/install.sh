#!/usr/bin/env bash
# Build and install Glint IME artifacts into an explicit prefix or an
# isolated test root. Never touches the default IME, user Fcitx5 config,
# dictionary, /etc, or running processes.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
repo_root=$PWD

prefix=""
isolated_root=""
if_present=0
while (($#)); do
  case "$1" in
    --prefix) prefix=${2:?}; shift 2 ;;
    --isolated-root) isolated_root=${2:?}; shift 2 ;;
    --if-present) if_present=1; shift ;;
    -h|--help)
      echo "usage: scripts/install.sh [--prefix DIR] [--isolated-root DIR]" >&2
      exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

if [[ -n $isolated_root && -n $prefix ]]; then
  echo "use either --prefix or --isolated-root, not both" >&2
  exit 2
fi
if [[ -n $isolated_root ]]; then
  isolated_root=$(readlink -m -- "$isolated_root")
  prefix="$isolated_root/prefix"
elif [[ -n $prefix ]]; then
  prefix=$(readlink -m -- "$prefix")
else
  isolated_root="$repo_root/artifacts/install-root"
  prefix="$isolated_root/prefix"
fi

if [[ -z $prefix || $prefix == "/" || $prefix == "$HOME" ]]; then
  echo "refusing unsafe install prefix: '$prefix'" >&2
  exit 2
fi

for tool in cargo cmake fcitx5; do
  if ! command -v "$tool" >/dev/null; then
    echo "missing $tool; run inside: ./scripts/nix.sh develop .#fcitx5 -c ./scripts/install.sh ..." >&2
    exit 2
  fi
done
if ! command -v c++ >/dev/null || ! command -v cc >/dev/null; then
  echo "no C/C++ compiler available (see docs/INSTALL.md)" >&2
  exit 2
fi


echo "== build Rust workspace =="
cargo build --release -p glint-cli -p glint-ffi -p glint-dict

tmp=$(mktemp -d "${TMPDIR:-/tmp}/glint-install.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
ffi_lib="$repo_root/target/release/libglint_ffi.so"
test -f "$ffi_lib"

echo "== build Fcitx5 addon =="
cmake -S fcitx5/glint-ime -B "$tmp/build" \
  -DCMAKE_INSTALL_PREFIX="$prefix" \
  -DGLINT_FFI_LIB="$ffi_lib" \
  -DGLINT_BUILD_TEST_DRIVER=OFF >/dev/null
cmake --build "$tmp/build" --parallel 2 >/dev/null
cmake --install "$tmp/build" >/dev/null

mkdir -p "$prefix/bin" "$prefix/share/doc/glint-ime" "$prefix/share/glint-ime"
install -m 755 "$repo_root/target/release/glint" "$prefix/bin/glint"
install -m 755 "$repo_root/target/release/glint-dict" "$prefix/bin/glint-dict"
install -m 644 LICENSE docs/INSTALL.md docs/UNINSTALL.md docs/MOZC-ROLLBACK.md \
  docs/CONFIG.md docs/LICENSE-POLICY.md "$prefix/share/doc/glint-ime/"
install -m 644 config/glint-ime.config.example.toml \
  "$prefix/share/glint-ime/config.example.toml"

manifest="$prefix/share/glint-ime/install-manifest.txt"
{
  echo "schema=glint-install/1"
  echo "prefix=$prefix"
  echo "installed_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "glint_bin=bin/glint"
  echo "dict_bin=bin/glint-dict"
  echo "settings_bin=bin/glint-settings"
  echo "settings_desktop=share/applications/glint-settings.desktop"
  echo "addon_so=lib/fcitx5/glint-ime.so"
  echo "ffi_so=lib/fcitx5/libglint_ffi.so"
  echo "addon_conf=share/fcitx5/addon/glint-ime.conf"
  echo "inputmethod_conf=share/fcitx5/inputmethod/glint-ime.conf"
  echo "docs=share/doc/glint-ime"
  echo "config_example=share/glint-ime/config.example.toml"
} >"$manifest"

if [[ -n $isolated_root ]]; then
  mkdir -p "$isolated_root"/{home,config/fcitx5,config/glint-ime,data/fcitx5/addon,data/fcitx5/inputmethod,cache,run}
  cp "$prefix/share/fcitx5/addon/glint-ime.conf" "$isolated_root/data/fcitx5/addon/glint-ime.conf"
  cp "$prefix/share/fcitx5/inputmethod/glint-ime.conf" "$isolated_root/data/fcitx5/inputmethod/glint-ime.conf"
  cp "$prefix/share/glint-ime/config.example.toml" "$isolated_root/config/glint-ime/config.toml"
  fcitx_prefix=$(dirname -- "$(dirname -- "$(readlink -f -- "$(command -v fcitx5)")")")
  for conf in testfrontend.conf testui.conf; do
    src="$fcitx_prefix/share/fcitx5/testing/addon/$conf"
    if [[ -f $src ]]; then
      cp "$src" "$isolated_root/data/fcitx5/addon/$conf"
    fi
  done
  cat >"$isolated_root/config/fcitx5/profile" <<'PROFILE'
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=glint-ime

[Groups/0/Items/0]
Name=glint-ime
Layout=us

[GroupOrder]
0=Default
PROFILE
  cat >"$isolated_root/env.sh" <<ENV
# Source this in a disposable shell to run Fcitx5 with the isolated Glint install.
export HOME="$isolated_root/home"
export XDG_CONFIG_HOME="$isolated_root/config"
export XDG_DATA_HOME="$isolated_root/data"
export XDG_CACHE_HOME="$isolated_root/cache"
export XDG_RUNTIME_DIR="$isolated_root/run"
export XDG_DATA_DIRS="$prefix/share:$fcitx_prefix/share"
export FCITX_ADDON_DIRS="$prefix/lib/fcitx5:$fcitx_prefix/lib/fcitx5"
export LD_LIBRARY_PATH="$prefix/lib/fcitx5\${LD_LIBRARY_PATH:+:\$LD_LIBRARY_PATH}"
export GLINT_IME_CONFIG="$isolated_root/config/glint-ime/config.toml"
unset DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS
ENV
  chmod 700 "$isolated_root/run"
fi

echo "installed_prefix=$prefix"
if [[ -n $isolated_root ]]; then
  echo "isolated_root=$isolated_root"
  echo "env_script=$isolated_root/env.sh"
fi
echo "default_ime_modified=no"
if (( if_present )); then exit 0; fi
